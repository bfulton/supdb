//! A live store under a cipher the caller supplies (`Encryption::Cipher`).
//!
//! The other way a store is kept under a key is the kernel's
//! (`crate::dirkey`): there the page cache holds the plaintext and nothing
//! on a read path changes, on a filesystem that can encrypt. This one is the
//! engine's own, for a caller who brings the cipher: any filesystem, no
//! privilege, the caller's key wherever the caller keeps it, every byte on
//! the device authenticated as well as encrypted, and files that are
//! ciphertext wherever they are copied to.
//!
//! What it costs is where the plaintext lives. A store reads by lending
//! from mappings, so the plaintext has to be in memory something can map,
//! and with the cipher in the process that memory is the process's, where
//! a plain store's is the kernel's page cache. So a store under a cipher
//! keeps a cache of its own (`super::pager`): each file is address space
//! its plaintext's length, a chunk of which is decrypted from the file's
//! envelope (`crate::crypt`) where something first reads it and given back
//! once the cache is past its budget (`StoreCipher::cache_bytes`) and
//! nothing has read it lately. A store of any size runs in the cache it is
//! given, at the rate of its misses, as a plain store runs in the memory
//! the kernel has for it; an open decrypts and checks each file's first
//! chunk, and with it the header, and what the file's reader asks for to
//! open it; and a store holds no descriptor for a file once the file
//! has its envelope.
//!
//! What makes that possible is the readers asking their source for bytes
//! before they read them (`Bytes::piecewise`, `flatindex::Pieces`), which
//! a reader over a mapped file does not do: a file under a cipher is a
//! source that lends by the piece, and the engine names one reader type
//! for both.
//!
//! A file being written is a memory file, written by the code that writes
//! a plain store's, until it is finished and has its envelope
//! (`Vault::persist`); then it is the cache's (`Vault::settled`), which
//! takes the plaintext it was written as where it has room, so that a
//! store that fits its cache reads what it wrote without decrypting it,
//! and lets it go where it has not.
//!
//! What the cache's budget does not count is what a plain store holds in
//! the process too: the memtables, the block cache's forms, a scan's
//! snapshot. And the kernel's page cache holds the envelopes' ciphertext,
//! which is what a miss is read from, as it holds a plain store's files.
//!
//! # The door
//!
//! The engine names a file by a path in its directory and reaches it
//! through the functions here (`create`, `open`, `map`, `rename`,
//! `remove_file`, `names`, ...), each of which is the standard library's
//! call for a plain store. A store under a cipher is given a directory that
//! cannot exist: its marker file, `supdb.cipher`, with a name after it. The
//! functions here find the store by that directory and act on its files
//! as it holds them; a file operation that did not come through them fails
//! with "not a directory" and writes nothing, which is what keeps a path
//! the door was not put in front of from writing plaintext beside the
//! ciphertext.
//!
//! # What is in the directory
//!
//! - `supdb.cipher`: the marker. The store's id, the caller's name for the
//!   key, and the store's own key wrapped under the caller's cipher. A
//!   store without one is not under a cipher, and one with it opens under
//!   no other.
//! - `x-<token>`: a segment, as an envelope under a key drawn for that
//!   file; `x-<token>.o`, its ordered index, and `x-<token>.z`, its
//!   compact form where it has one (`zfile`), under the same key, each
//!   envelope bound to its kind and its token (`crypt::encrypt_for`), so
//!   that none opens in another's place. The
//!   names say nothing: a segment's own name carries its fences, the
//!   first bytes of two keys, and lives in the manifest. No manifest names the
//!   two beside a segment: each is a function of its segment, checked
//!   against it where it is opened and made again where it is missing.
//! - `manifest`, `manifest.alt`: the slots, each sealed under the store's
//!   key, naming each live segment with its token and its wrapped key.
//! - `wal-<id>`: the log, each commit a record sealed under a key drawn for
//!   that file and wrapped in its header, bound to the file's id and to the
//!   kind its header says (what a gap at the file's start means).
//! - `spare-<id>`: a log file retired and kept to be written again in
//!   place (`Options::recycle_wal`): its last life's records, or zeroes,
//!   under a key its next life does not have.
//! - `store.one`, in a store kept in one file (`Options::one_file`): the
//!   data file the envelopes are extents of, each under the name above
//!   that it would have had in the directory, in a table the vault holds
//!   (`Vault::one`, `onefile`). The sealed manifest lists each one's
//!   place behind the segments' names, tokens and keys, and an ordered
//!   index's and a form file's where a sync has covered them, which is
//!   how an open finds the two beside a segment there. An envelope is the
//!   bytes it is as a file, read through the same cache; what differs is
//!   that a retired one's room is written over and not freed, that a
//!   segment's sync is a sync of the data file and covers its index's
//!   envelope written ahead of it, and that no envelope has a name for
//!   the directory to make durable.
//!
//! # Keys and nonces
//!
//! The caller's cipher (`crypt::KeyWrap`) is used for one thing, wrapping
//! the store's key in the marker: where the store is made, where it is
//! handed to another of the caller's keys, and once where a store of
//! v0.1.0's is first opened; and unwrapping it at each open. That is what
//! lets it be slow, or somewhere else, and fail. Everything after is under
//! ciphers the caller's constructor makes from 32-byte keys the store
//! draws: the store's key, a key for each segment, which its ordered index and
//! its form file are under too, and one for each log file.
//!
//! No key the store seals many things under sees a nonce it has to count
//! across opens. A wrap of a file's key, and a manifest's slot, draws a
//! salt of sixteen bytes and is sealed under a key derived from the
//! store's and the salt (HKDF-SHA-256), made for that seal alone, with a
//! nonce drawn for it too: nothing under the store's key is counted, and
//! two seals share a key only where two salts collide. Under a file's key
//! a nonce is the envelope's chunk index behind eight bytes drawn from the
//! envelope's id, drawn where the envelope is written, so a file sealed
//! twice -- a form file written again -- is under nonces of its own; and
//! for the log, the one place a count is kept, a record's count behind
//! eight bytes drawn for that record from the kernel's generator in the
//! vDSO, without a system call, where the kernel gives one (Linux 6.11
//! on), and behind eight bytes drawn at each begin and resume of the file
//! where it does not (`Nonces`).
//!
//! A child of a `fork` draws apart from its parent before it seals
//! anything. A copy of the process it cannot see -- a virtual machine's
//! snapshot resumed twice -- draws apart where the platform lets it: the
//! vDSO's generator is thrown away once the kernel's has moved on, which
//! it does where the hypervisor says the machine was copied (vmgenid), so
//! two copies repeat a log nonce only where sixty-four random bits agree
//! as well; and where the hypervisor maps its clock page (`/dev/vmclock0`,
//! Linux 6.13 on), whose disruption marker it moves before a restored copy
//! runs, the next record draws again before the kernel has handled the
//! resume, from a generator not yet reseeded, so that the two copies draw alike
//! until it has. On a kernel without the vDSO's generator and with no clock
//! page, two copies go on from one count under the key of the log file that was
//! live, and seal under each other's nonces there and under no other key; where
//! the kernel does not reseed at the resume either, the salts, ids and keys the
//! two copies draw next can repeat as well.
//!
//! # What an attacker who can write the directory can and cannot do
//!
//! Any byte changed in a segment, an index, a form file, a manifest or a
//! log record is found, and none is ever read as data. A file's bytes are checked where
//! they are decrypted, which is where they are first read: a header that
//! is not the file's is refused where the file is opened, and a chunk
//! that fails its tag at the read that wants it, which answers with an
//! error, as every operation of the store does from then on
//! (`pager::Pager::check`) -- the readers' answers are options in which
//! bytes that did not read and a key that is not there look alike, so the
//! failure is remembered and asked for at each operation's end, and a
//! merge that met one publishes nothing. A manifest slot that fails is
//! passed over for the other slot, as a torn one is, and the store opens
//! as the state that slot names or is refused where the log no longer
//! reaches back to it. A log record that fails is where the log ends, as
//! a torn tail is. A log file's header that does not open as what it says
//! is refused; one the store wrote for another file reads as a log with
//! nothing in it, as the last life's header a crash at a rotation leaves.
//! So what a changed byte can do is what a crash can do or the log cut at
//! a record's end, or make the store refuse to be read, and no more: the
//! store answers as a state it once acknowledged, or does not answer. A
//! file put under another's name fails its first tag, whatever its kind.
//!
//! A whole file put back is another matter: a log file from a history the
//! store left behind after a cut, whose records open under its key as
//! readily as this history's. The log is one chain, in which each record's
//! tag covers the tag of the record before it, and a file's first the tag
//! of the last record sealed before the file, which its header holds as its
//! link (`Link`), bound to its key's wrap. The slot says the place in the
//! chain where what it covers ends (`Place`). An open reads the log from
//! there, takes nothing that does not follow it, and reads no record before
//! it: a file before the place it does not read, and one at it or after it
//! that was not written after what the open holds is refused (`Wal::replay`).
//! Two are not: a file whose records go on from the place where the slot covers
//! batches that were held and never written (`Wal::drop_covered`), and one of
//! v0.1.0's form, whose records are in no chain.
//!
//! What a directory cannot refuse is the store taken back to an earlier
//! state of itself: an old copy of the whole directory, or the log cut at a
//! record's end -- which is all a page header rewritten under its public
//! checksum can do, by naming less as durable than was. Nothing in a
//! directory can say that a newer one existed. The caller can: the mark it
//! holds outside the store (`CipherMark`) names the store's id and how far
//! on it was durable, and an open given one refuses another store and a
//! store behind it. What a mark does not see is which history it stands
//! in. Where the store went on from an earlier state of itself -- an older
//! copy, or a crash or a cut that took commits no sync had covered -- any
//! copy of the history it left that stands past the mark opens under it,
//! whichever marks the opens between were given.
//!
//! And what is not hidden: how many files the store has and how large each
//! is, the size of each commit in the log, how many records the store has
//! taken, which each log page's header says as of the page's writing, how
//! many times a manifest was published, the store's id, and the caller's
//! name for its key.
//!
//! # Keys and plaintext in memory
//!
//! Every key the store draws or unwraps, and every cipher it makes of one,
//! the caller's included, lives in memory of its own (`pager::secret`):
//! left out of a core file (`MADV_DONTDUMP`) and locked so that the kernel
//! never writes it to swap (`mlock`; a lock the platform refuses is counted,
//! `CipherCounts::secret_unlocked`, and the store goes on). A key is drawn
//! and unwrapped where it stays, a cipher is built and moved there with the
//! stack it was built on zeroed after, and each piece is zeroed where it is
//! given back. What that covers of a cipher is the cipher's value: one that
//! keeps its key behind a pointer of its own keeps it where it put it, and
//! wipes it there (`crypt::Aead`).
//!
//! The plaintext the store holds for a while is left out of a core file
//! too, and given back whole: the cache's views of its files, a writer's
//! mapping of a run it is writing, a merge's stream, and the log as an open
//! replays it (`pager::PlainBuf`), which grows by moving its pages and so
//! leaves no copy behind. It is not locked: the cache is as large as the
//! store's working set, and swap is the machine's to encrypt or turn off.
//! Not covered: what a caller is handed or copies out, and what any store
//! holds in its heap, the memtables and the block cache's forms among it.
//!
//! # A file beside a segment, written again
//!
//! A segment's compact form is built after the segment, by a reader of
//! the segment's records through the store's cache, and may be built more
//! than once: in another coding, or after a page of it failed a check.
//! Its envelope is written under the segment's token and key
//! (`Vault::persist_form`) under a temp name and renamed over its own, so
//! that a reader's view of the form before keeps the file it was opened
//! on; an open learns of it where the engine first asks after it
//! (`companion`), since nothing names it but its place; and it leaves the
//! directory with its segment.
//!
//! # A file written and mapped at once
//!
//! Ordered ingest's run is a segment open for append that its table reads
//! through a mapping while it is written, and a plain store makes it
//! durable by syncing it at every commit. Here the run's file is a memory
//! file like any other being written, so its commits go to the log as
//! well, sealed as any commit's are, and the file gets its envelope once
//! the run closes. A file a writer has mapped for itself
//! (`open_mapped`) is held in memory for as long as the mapping stands
//! (`Mapped`): its envelope is written where the file is finished, and
//! the cache takes the file over, to give its pages back, only once the
//! last such mapping has gone.

// The door (scripts/door/clippy.toml, tests/data/door.txt): the door itself.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use crate::bytes::{store_open, MmapBytes};
#[cfg(feature = "cipher")]
use crate::crypt::{self, random, EncryptOptions};
use crate::crypt::{Aead, KeyWrap, NONCE, TAG};
use crate::error::said_at;
#[cfg(feature = "cipher")]
use std::collections::HashMap;
use std::fs::{File as OsFile, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use super::onefile::{self, Descriptor, ExtFile, One};
use super::pager::secret::Secret;
#[cfg(feature = "cipher")]
use super::pager::Back;
#[cfg(feature = "cipher")]
use super::pager::Paged;
#[cfg(feature = "cipher")]
use super::pager::Pager;
pub use super::pager::PagerCounts;
#[cfg(feature = "cipher")]
use super::pager::PlainBuf;
#[cfg(feature = "cipher")]
use super::pager::Seen;
use super::pager::{self, SecretAead};
#[cfg(feature = "cipher")]
use crate::bytes::Paging;

/// The length of a key the store draws for itself or for a file.
pub const KEY: usize = 32;

/// The salt a wrap under the store's key draws for itself, from which the
/// key it is sealed under is derived (`Vault::sealer`).
const SALT: usize = 16;

/// A key wrapped under the store's: `salt | nonce | ciphertext | tag`,
/// sealed under a key derived from the store's and the salt, which the
/// wrap draws for itself, as it draws its nonce. No count is kept under
/// any key the store's wraps are sealed under, so nothing a copy of the
/// process repeats is a nonce under one of them.
pub(crate) const WRAPPED: usize = SALT + NONCE + KEY + TAG;
/// A tag's length, as the log's header lays out a link (`Link`).
pub(crate) const TAG_LEN: usize = TAG;

/// A wrap as v0.1.0 wrote them, `nonce | ciphertext | tag` under the
/// store's key itself: read where one stands, and written only where a log
/// file of that release's form is given its header again.
pub(crate) const WRAPPED_V2: usize = NONCE + KEY + TAG;

/// A key wrapped under the store's, in either form, and which.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Wrapped {
    b: [u8; WRAPPED],
    len: u8,
}

impl Wrapped {
    /// The wrap's bytes.
    #[cfg(feature = "cipher")]
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.b[..usize::from(self.len)]
    }

    /// `b` as a wrap, where it is one's length in either form.
    #[cfg(feature = "cipher")]
    pub(crate) fn read(b: &[u8]) -> Option<Wrapped> {
        if b.len() != WRAPPED && b.len() != WRAPPED_V2 {
            return None;
        }
        let mut w = Wrapped {
            b: [0; WRAPPED],
            len: b.len() as u8,
        };
        w.b[..b.len()].copy_from_slice(b);
        Some(w)
    }
}

impl std::fmt::Debug for Wrapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Wrapped({} bytes)", self.len)
    }
}

/// A file's token: what its envelope is named by in the directory.
pub(crate) type Token = [u8; 16];

/// A slot opened: its manifest, the files behind it, and where in the log
/// what it covers ends, where the slot says (`seal_manifest`).
#[cfg(feature = "cipher")]
pub(crate) type SlotOpened = (Vec<u8>, Vec<FileKey>, Option<Place>);

/// What a manifest holds of each segment it names: the token its envelope
/// is under, and its key wrapped under the store's.
pub(crate) type FileKey = (Token, Wrapped);

#[cfg(feature = "cipher")]
type DynAead = dyn Aead + Send + Sync;
/// A cipher made from a key the store drew, placed where its key schedule
/// is left out of a core file and swap (`pager::secret`).
type Maker = dyn Fn(&[u8; KEY]) -> Result<SecretAead> + Send + Sync;
/// The caller's wrap of the store's key (`crypt::KeyWrap`).
type DynWrap = dyn KeyWrap + Send + Sync;

/// The cipher a live store is kept under.
///
/// Two things, both the caller's. `master` wraps the key the store draws
/// for itself under the caller's own (`crypt::KeyWrap`: a key service, or
/// any `Aead` under the caller's key), and the store uses it for that one
/// thing: a wrap where the store is made or its marker written again, an
/// unwrap where it is opened. `data`
/// makes a cipher of the same kind from a 32-byte key, and everything the
/// store writes is under ciphers it makes: of the store's key, of a key drawn
/// for each segment, which its ordered index and its form file are under too,
/// and of one drawn for each log file. So the caller's key encrypts 32 bytes a
/// store and may live wherever the caller keeps it, and no key meets more
/// nonces than its kind allows.
///
/// ```ignore
/// let cipher = StoreCipher::new(Gcm::new(&my_key), |k| Gcm::new(k)).key_id(7);
/// let opts = Options { encryption: Encryption::Cipher(cipher), ..Options::default() };
/// let db = Db::create(dir, opts)?;
/// ```
pub struct StoreCipher {
    /// The caller's cipher where it was placed, or why it could not be:
    /// answered where the store is made or opened (`StoreCipher::master`).
    master: Arc<std::result::Result<Secret<DynWrap>, String>>,
    data: Arc<Maker>,
    key_id: u64,
    cache: Option<u64>,
    /// The mark the caller holds of the store, which an open holds it to
    /// (`StoreCipher::expect`). Behind an `Arc`, so that a cipher's options
    /// take no more room for it: they are a variant of `Encryption`, whose
    /// size is `Options`' in a store in the clear as well.
    expect: Option<Arc<CipherMark>>,
    beside: bool,
    drops_keep: bool,
    room: Option<StoreRoom>,
}

/// A room handed to a store in place of the platform's
/// (`StoreCipher::cache_room`): what its plaintext may hold, given what it
/// holds.
type RoomFn = dyn Fn(u64) -> Option<u64> + Send + Sync;

/// A store's own room, after the least its cache is given of it whatever is
/// coming and whatever it lately held past its budget.
type StoreRoom = (u64, Arc<RoomFn>);

impl StoreCipher {
    /// A store's cipher from what wraps its key under the caller's -- a
    /// key service, or a cipher under the caller's key -- and the
    /// constructor of a cipher from a key the store draws.
    pub fn new<M, A, D>(master: M, data: D) -> StoreCipher
    where
        M: KeyWrap + Send + Sync + 'static,
        A: Aead + Send + Sync + 'static,
        D: Fn(&[u8; KEY]) -> A + Send + Sync + 'static,
    {
        // The caller's cipher moved where its key schedule stays out of a
        // core file and swap, as every cipher the store makes is. Where
        // that memory cannot be had the failure is kept, and answered
        // where the store is made or opened (`master`).
        let master = Secret::place(move || master)
            .map(|m| m.map_ptr(|p| p as *mut DynWrap))
            .map_err(|e| e.to_string());
        StoreCipher {
            master: Arc::new(master),
            data: Arc::new(move |k| pager::secret_aead(|| data(k))),
            key_id: 0,
            cache: None,
            expect: None,
            beside: false,
            drops_keep: false,
            room: None,
        }
    }

    /// The plaintext of its files the store may hold in memory, in bytes:
    /// what it has decrypted and not given back. A store reads through
    /// this cache,
    /// decrypting a chunk of a file where it is first read and giving the
    /// chunks least lately read back once the cache is past this, so a
    /// store of any size runs in it, at the rate of its misses. Unset, it
    /// follows the room: the memory the process may use (its control
    /// group's limit or the machine's) less what the process itself
    /// holds, less a margin, read again as the store runs, shared between
    /// the stores of the process that follow it, and sixty-four mebibytes
    /// at least, or an eighth of the limit where that is less; or, where the
    /// caller states the memory
    /// (`Options::memory_budget`), what that leaves beside the store's
    /// tables and its block cache's share. Plaintext the store holds is memory the kernel cannot
    /// take back, where a store in the clear's page cache gives way to
    /// whatever the process allocates, so the store gives way itself: its
    /// cache shrinks as the process grows and grows as it shrinks. A size
    /// set here is held to whatever the process does beside it, and one
    /// near the limit under a process that grows is a process killed.
    ///
    /// The budget is of the files' plaintext in memory, by the whole pages it
    /// lies in, so that a chunk read by itself is two of them. It is where
    /// the cache gives back, not a line it never passes: a file being written is in
    /// memory whole until it is sealed into the directory, a read holds
    /// what it was lent until it ends or rests, and the store's own work
    /// waits for a cache past its budget before a caller's read does. The
    /// memtables and the block cache are not in it, as they are not in
    /// the page cache for a plain store (`Options::scan_cache_bytes`).
    pub fn cache_bytes(mut self, bytes: u64) -> StoreCipher {
        self.cache = Some(bytes);
        self
    }

    /// The cache's size as `cache_bytes` set it, or `None` where the cache
    /// follows the room: what decides a store's budget, where the budget
    /// itself is a reading of the room that moves with the process and is
    /// shared between the stores of the process that follow it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn cache_bytes_set(&self) -> Option<u64> {
        self.cache
    }

    /// A room in the platform's place, for a test: what the store's
    /// plaintext may hold, given what it holds, asked as the platform is
    /// asked. Nothing where `cache_bytes` is set.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn cache_room(
        mut self,
        room: impl Fn(u64) -> Option<u64> + Send + Sync + 'static,
    ) -> StoreCipher {
        self.room = Some((0, Arc::new(room)));
        self
    }

    /// The cipher of a store whose caller states its memory
    /// (`Options::memory_budget`), `room` the least of it the cache is given
    /// and what the statement leaves a cache that holds so many bytes as
    /// the store stands: the cache's room where neither a size nor a room
    /// is set, and the platform is not read for it.
    #[cfg(feature = "cipher")]
    pub(crate) fn within(
        mut self,
        room: Option<(u64, impl Fn(u64) -> u64 + Send + Sync + 'static)>,
    ) -> StoreCipher {
        if let (Some((least, room)), None, None) = (room, self.cache, &self.room) {
            self.room = Some((least, Arc::new(move |held| Some(room(held)))));
        }
        self
    }

    /// Whether a merge reads its inputs beside the store's cache: each
    /// chunk decrypted into a buffer of the merge's own, which its rests
    /// write again, a chunk the cache holds copied from it, and nothing of
    /// the inputs put into the cache or given back from it. Whatever this
    /// says, a merge does so for the inputs that do not fit a cache whose
    /// budget is what others leave of a room (`pager::Hold::beside`). As
    /// shipped, off elsewhere: priced against the shape that reads them
    /// through the cache it read the pass after a full rewrite better and the
    /// passes after the load worse, the cache coming out of the load holding
    /// the merges' outputs where it had held their inputs (`ROADMAP.md`).
    #[doc(hidden)]
    pub fn merges_beside_cache(mut self, on: bool) -> StoreCipher {
        self.beside = on;
        self
    }

    /// Whether a drop of a file's pages (`Bytes::advise_dontneed`, the
    /// raw records of a partition its form file serves, a build's drop
    /// behind it) leaves the plaintext it covers in the store's cache, to
    /// be given back as the cache gives anything back, and drops the
    /// kernel's cache of the envelope alone. As shipped, off: the units
    /// wholly inside the range are given back at the evictor's next turn,
    /// whatever the budget, as a plain store's drop gives back its pages.
    /// On is a test's control (`tests/zpages.rs`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn drops_keep_plaintext(mut self, keep: bool) -> StoreCipher {
        self.drops_keep = keep;
        self
    }

    /// Whether `merges_beside_cache` is set: a test's look at an arm.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn merges_beside_cache_set(&self) -> bool {
        self.beside
    }

    /// The store opened is to be the one `mark` is of, as far on as it says
    /// (`Db::cipher_mark`): an open refuses, with the directory as found,
    /// a store of another id -- another store under the same key, put in
    /// this one's place whole -- and a store whose history ends before the
    /// mark's sequence: one taken back to an earlier copy of itself, or
    /// whose log was cut at a record's end. Nothing inside a directory can
    /// say that a newer one existed; the mark, kept by the caller outside
    /// it, does. A `create` given one is refused: a new store is no store
    /// a mark was taken of.
    pub fn expect(mut self, mark: CipherMark) -> StoreCipher {
        self.expect = Some(Arc::new(mark));
        self
    }

    /// The caller's name for its key, written in the store's marker in the
    /// clear and read back by `key_id` without the key: how a caller with
    /// several keys finds the one a store wants. Zero unless set.
    pub fn key_id(mut self, id: u64) -> StoreCipher {
        self.key_id = id;
        self
    }
}

/// A cipher's options cloned out of line: they are a variant of
/// `Encryption`, and a clone of `Options` -- a store in the clear's too, at
/// each table sealed (`Db::seal_table`) and each upkeep handed over
/// (`Db::hand_over_upkeep`) -- carried their clone inline, whose registers
/// moved the clear store's path by five instructions a clone when a field
/// of a cipher's was added. Here what a cipher holds costs a store in the
/// clear nothing.
impl Clone for StoreCipher {
    #[inline(never)]
    fn clone(&self) -> StoreCipher {
        StoreCipher {
            master: self.master.clone(),
            data: self.data.clone(),
            key_id: self.key_id,
            cache: self.cache,
            expect: self.expect.clone(),
            beside: self.beside,
            drops_keep: self.drops_keep,
            room: self.room.clone(),
        }
    }
}

impl StoreCipher {
    /// The mark the caller holds, if it gave one.
    #[cfg(feature = "cipher")]
    pub(crate) fn expected(&self) -> Option<CipherMark> {
        self.expect.as_deref().copied()
    }

    /// The caller's cipher, or the failure to place it.
    fn master(&self) -> Result<&DynWrap> {
        match &*self.master {
            Ok(m) => Ok(&**m),
            Err(e) => Err(Error::other(format!(
                "the caller's cipher could not be placed in memory kept out of a core file: {e}"
            ))),
        }
    }
}

impl std::fmt::Debug for StoreCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "StoreCipher {{ key_id: {} }}", self.key_id)
    }
}

/// Where a store under a cipher stands, as the caller holds it outside the
/// store: the store's id, and a sequence below which every commit was
/// durable when a call that promises durability returned (`Db::sync`,
/// `Db::flush`, a commit the policy synced). Read after such a call
/// (`Db::cipher_mark`), kept wherever the caller keeps what it trusts, and
/// given back to the open (`StoreCipher::expect`), which refuses a store of
/// another id or one whose history ends before the mark. A mark never
/// names a commit a crash can take: what it says is what the store had
/// put on the device.
///
/// What a mark does not see is which history it stands in. Where the store
/// went on from an earlier state of itself -- an older copy, or a crash or
/// a cut that took commits no sync had covered -- any copy of the history
/// it left that stands past the mark opens under it, whichever marks the
/// opens between were given. A mark taken after every sync that is relied
/// on, the newest kept, narrows that to the copies past the newest sync,
/// and does not close it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CipherMark {
    store: [u8; 16],
    seq: u64,
}

impl CipherMark {
    /// The mark's bytes, to be kept: the store's id and the sequence,
    /// little-endian.
    pub fn to_bytes(&self) -> [u8; 24] {
        let mut b = [0u8; 24];
        b[..16].copy_from_slice(&self.store);
        b[16..].copy_from_slice(&self.seq.to_le_bytes());
        b
    }

    /// A mark from the bytes `to_bytes` gave.
    pub fn from_bytes(b: [u8; 24]) -> CipherMark {
        CipherMark {
            store: b[..16].try_into().unwrap(),
            seq: u64::from_le_bytes(b[16..].try_into().unwrap()),
        }
    }

    /// The store's id (`supdb::cipher_store_id`).
    pub fn store(&self) -> [u8; 16] {
        self.store
    }

    /// The sequence below which every commit was durable.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub(crate) fn new(store: [u8; 16], seq: u64) -> CipherMark {
        CipherMark { store, seq }
    }
}

#[cfg(feature = "cipher")]
fn hex16(b: &[u8; 16]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A key the store drew, zeroed where it is dropped. In a box of its own,
/// so that a move of the key, or of whatever holds it, moves a pointer and
/// leaves no copy of the key behind: the one place it lies is the place
/// the drop zeroes. What the caller's cipher makes of it (a key schedule)
/// is the cipher's to wipe.
struct Key(Secret<[u8; KEY]>);

impl Key {
    /// A key of zeroes, to be filled where it lies.
    fn zeroed() -> Result<Key> {
        Secret::place(|| [0u8; KEY]).map(Key)
    }

    #[cfg(feature = "cipher")]
    fn draw() -> Result<Key> {
        let mut k = Key::zeroed()?;
        drawn(&mut k.0[..])?;
        Ok(k)
    }

    #[cfg(feature = "cipher")]
    fn bytes(&self) -> &[u8; KEY] {
        &self.0
    }
}

fn refused(msg: &str) -> Error {
    Error::new(ErrorKind::InvalidData, msg)
}

/// Nonces under a log file's key, the one key the store seals under at a
/// rate a draw from the operating system for each would show in a commit:
/// eight random bytes and a count behind them, the eight drawn again when
/// the count is spent, in a child of a `fork`, and where the platform says
/// the machine was copied or moved (`generation`).
///
/// The prefix is drawn where the file's key is first used by this open, at
/// each begin and resume, and a file's key serves the opens of one file:
/// two draws under one key collide by the birthday bound over a file's
/// opens. A process copied whole copies the prefix and the count with it.
/// A `fork` is seen, by a count each child raises (`forks`), and the child
/// draws a prefix of its own before its first nonce. A copy the process
/// cannot see -- a virtual machine's snapshot resumed twice -- is seen
/// where the platform maps a counter the hypervisor moves before the copy
/// runs (`/dev/vmclock0`'s disruption marker), at the next nonce, which
/// draws again from the kernel's generator: a prefix of its own once the kernel
/// has reseeded for the same event, and the other copy's until then. Where the
/// platform has none, both copies go on from the same count, and a nonce each
/// seals under the live log file's key is the other's: under that key alone,
/// since every other key the store seals under is drawn where it is used, or
/// derived from a salt drawn there.
#[cfg(feature = "cipher")]
struct Nonces {
    prefix: [u8; 8],
    next: u32,
    /// The forks this process's line had seen when the prefix was drawn.
    forks: u64,
    /// The platform's generation when the prefix was drawn.
    generation: u64,
    /// The vDSO's generator, where the kernel gives one: each nonce's eight
    /// bytes drawn from it, as cheaply as a call (`crypt::vdso`).
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    fast: Option<crypt::vdso::State>,
}

/// The platform's word that the machine was copied or moved: the
/// disruption marker of the hypervisor's clock page (`vmclock`, Linux 6.13
/// on), which the hypervisor moves before a restored snapshot or a
/// migrated machine runs again, read by one load from a mapping made once
/// a process. Zero where the platform has no such page. Under a cipher
/// only: nothing else asks.
#[cfg(feature = "cipher")]
fn generation() -> u64 {
    static PAGE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let at = *PAGE.get_or_init(|| vmclock_page(Path::new("/dev/vmclock0")));
    at.map_or(0, vmclock_marker).wrapping_add(generation_seam())
}

/// The disruption marker of the clock page mapped at `p` (`vmclock_page`).
#[cfg(feature = "cipher")]
fn vmclock_marker(p: usize) -> u64 {
    // SAFETY: a page mapped read-only for the process's life and never
    // unmapped here; the marker is an aligned word of it, which the
    // hypervisor writes whole.
    u64::from_le(unsafe {
        (*((p + VMCLOCK_DISRUPTION) as *const AtomicU64)).load(Ordering::Acquire)
    })
}

/// Whether a test asks for the counted nonces alone, the vDSO's generator
/// set aside: what a platform without it runs.
#[cfg(all(
    test,
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[cfg(feature = "cipher")]
static COUNTED_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(all(
    test,
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[cfg(feature = "cipher")]
fn counted_only() -> bool {
    COUNTED_ONLY.load(Ordering::Relaxed)
}

#[cfg(all(
    not(test),
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[cfg(feature = "cipher")]
#[inline(always)]
fn counted_only() -> bool {
    false
}

/// What a test moves in the platform's place: the copies of a process a
/// test makes see the generation move as a resumed snapshot's do.
#[cfg(feature = "cipher")]
#[cfg(test)]
static GENERATION_SEAM: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "cipher")]
#[cfg(test)]
fn generation_seam() -> u64 {
    GENERATION_SEAM.load(Ordering::Relaxed)
}

#[cfg(feature = "cipher")]
#[cfg(not(test))]
#[inline(always)]
fn generation_seam() -> u64 {
    0
}

/// `struct vmclock_abi` (include/uapi/linux/vmclock-abi.h): its magic, and
/// where its disruption marker lies.
#[cfg(feature = "cipher")]
#[cfg(target_os = "linux")]
const VMCLOCK_MAGIC: u32 = 0x4b4c_4356;
#[cfg(feature = "cipher")]
const VMCLOCK_DISRUPTION: usize = 16;

/// The hypervisor's clock page at `path` mapped read-only, where the
/// platform has one that says it is one.
#[cfg(feature = "cipher")]
fn vmclock_page(path: &Path) -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let f = OsFile::open(path).ok()?;
        // SAFETY: a new read-only shared mapping of the device's page,
        // kept for the process's life.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ,
                libc::MAP_SHARED,
                f.as_raw_fd(),
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return None;
        }
        // SAFETY: the first word of the page just mapped.
        let magic = unsafe { std::ptr::read_volatile(p as *const u32) };
        if u32::from_le(magic) != VMCLOCK_MAGIC {
            // SAFETY: the mapping just made, read by nobody else.
            unsafe { libc::munmap(p, 4096) };
            return None;
        }
        Some(p as usize)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

#[cfg(feature = "cipher")]
impl Nonces {
    #[cfg(feature = "cipher")]
    fn new() -> Result<Nonces> {
        let forks = super::forked::forks()?;
        let generation = generation();
        let mut prefix = [0u8; 8];
        drawn(&mut prefix)?;
        Ok(Nonces {
            prefix,
            next: 0,
            forks,
            generation,
            #[cfg(all(
                target_os = "linux",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))]
            fast: if counted_only() {
                None
            } else {
                crypt::vdso::State::new()
            },
        })
    }

    #[cfg(feature = "cipher")]
    fn take(&mut self) -> Result<[u8; NONCE]> {
        let forks = super::forked::forks_now();
        let generation = generation();
        if forks != self.forks || generation != self.generation {
            drawn(&mut self.prefix)?;
            self.next = 0;
            self.forks = forks;
            self.generation = generation;
        }
        // Each nonce's eight bytes drawn afresh where the vDSO gives the
        // kernel's generator: a copy of the process the process cannot see
        // draws apart from the original once the kernel's generator has
        // moved on, which it does at the copy's resume, and two copies
        // repeat a nonce only where sixty-four random bits agree too. The
        // count behind them still keeps one history's nonces apart.
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        if let Some(f) = &mut self.fast {
            if !f.fill(&mut self.prefix) {
                drawn(&mut self.prefix)?;
            }
        }
        let mut n = [0u8; NONCE];
        n[..8].copy_from_slice(&self.prefix);
        n[8..].copy_from_slice(&self.next.to_le_bytes());
        match self.next.checked_add(1) {
            Some(next) => self.next = next,
            None => {
                drawn(&mut self.prefix)?;
                self.next = 0;
            }
        }
        Ok(n)
    }
}

/// `plain` sealed under `aead`: `nonce | ciphertext | tag`.
#[cfg(feature = "cipher")]
fn seal(aead: &DynAead, nonce: [u8; NONCE], aad: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    // Zeroed where the cipher panics, which may leave the bytes as they were.
    let mut out = crypt::Wiped(Vec::with_capacity(NONCE + plain.len() + TAG));
    out.0.extend_from_slice(&nonce);
    out.0.extend_from_slice(plain);
    let tag = pager::caught("encrypted", || {
        Ok(aead.encrypt(&nonce, aad, &mut out.0[NONCE..]))
    })?;
    out.0.extend_from_slice(&tag);
    Ok(std::mem::take(&mut out.0))
}

/// What `seal` sealed, or nothing where the tag does not hold: zeroed
/// where it is dropped, since what is sealed is keys, and a manifest that
/// names the store's files by their fences. A cipher that panics says
/// neither, and is an error.
#[cfg(feature = "cipher")]
fn unseal(aead: &DynAead, aad: &[u8], sealed: &[u8]) -> Result<Option<crypt::Wiped>> {
    let Some(body) = sealed.len().checked_sub(NONCE + TAG) else {
        return Ok(None);
    };
    let nonce: [u8; NONCE] = sealed[..NONCE].try_into().unwrap();
    let tag: [u8; TAG] = sealed[NONCE + body..].try_into().unwrap();
    // Whatever the cipher leaves there on a failure is nobody's to see,
    // and goes zeroed with it.
    let mut plain = crypt::Wiped(sealed[NONCE..NONCE + body].to_vec());
    let holds = pager::caught("decrypted", || {
        Ok(aead.decrypt(&nonce, aad, &mut plain.0, &tag))
    })?;
    Ok(holds.then_some(plain))
}

/// The key `seal` sealed, or nothing where the tag does not hold or what
/// it held is not a key: copied straight into a `Key`, and the unsealed
/// bytes zeroed. An error is the memory for the key refused, which says
/// nothing of the wrap.
#[cfg(feature = "cipher")]
fn unseal_key(aead: &DynAead, aad: &[u8], sealed: &[u8]) -> Result<Option<Key>> {
    if sealed.len() != NONCE + KEY + TAG {
        return Ok(None);
    }
    let nonce: [u8; NONCE] = sealed[..NONCE].try_into().unwrap();
    let tag: [u8; TAG] = sealed[NONCE + KEY..].try_into().unwrap();
    // Opened where the key stays, so that its plaintext is never anywhere
    // else; a key that does not open drops there, zeroed.
    let mut key = Key::zeroed()?;
    key.0.copy_from_slice(&sealed[NONCE..NONCE + KEY]);
    let holds = pager::caught("decrypted", || {
        Ok(aead.decrypt(&nonce, aad, &mut key.0[..], &tag))
    })?;
    Ok(holds.then_some(key))
}

// ---------------------------------------------------------------- marker --

/// The marker's name, and the directory a store under a cipher is given:
/// a regular file, so nothing can be made under it.
pub(crate) const MARKER: &str = "supdb.cipher";
const MARKER_MAGIC: &[u8; 8] = b"supdbCS\0";
/// The layout of the store's sealed files, which the marker names. 3: each
/// wrap under the store's key sealed under a key of its own, derived from
/// a salt it draws (`Wrapped`), the manifest's slot so too, each log file
/// bound to the one before it, and the caller's wrap of the store's key of
/// any length (`crypt::KeyWrap`). A store of version 2, v0.1.0's, is read
/// and its marker written anew as 3 at its first open (`finish_open`); a
/// build of version 2 refuses 3 by the version. Version 1 is refused.
const MARKER_VERSION: u32 = 3;
/// v0.1.0's: `magic 8 | version u32 | zero u32 | key_id u64 | store id 16`,
/// and then the store's key wrapped under the caller's cipher, sixty bytes,
/// with those forty as its associated data.
const MARKER_V2: u32 = 2;
const MARKER_HEAD_V2: usize = 40;
const MARKER_LEN_V2: usize = MARKER_HEAD_V2 + WRAPPED_V2;
/// `magic 8 | version u32 | zero u32 | key_id u64 | store id 16 | bound
/// u64`, which the caller's wrap is bound to, then `u32 len` and the wrap.
/// `bound` is the first log file of this layout: a log file of v0.1.0's
/// form at or past it is not the store's (`Vault::log_bound`).
const MARKER_HEAD: usize = 48;
/// The longest wrap of the store's key the marker holds: a key service's
/// envelope is some hundreds of bytes.
const MARKER_WRAP_MAX: usize = 4096;

/// What a marker says.
struct Marker {
    version: u32,
    key_id: u64,
    store_id: [u8; 16],
    bound: u64,
    /// What the caller's wrap is bound to, and the wrap.
    head: Vec<u8>,
    wrap: Vec<u8>,
}

fn marker_head(key_id: u64, store_id: &[u8; 16], bound: u64) -> [u8; MARKER_HEAD] {
    let mut h = [0u8; MARKER_HEAD];
    h[..8].copy_from_slice(MARKER_MAGIC);
    h[8..12].copy_from_slice(&MARKER_VERSION.to_le_bytes());
    h[16..24].copy_from_slice(&key_id.to_le_bytes());
    h[24..40].copy_from_slice(store_id);
    h[40..48].copy_from_slice(&bound.to_le_bytes());
    h
}

/// A marker read after its form: the magic, the version, the zero word and
/// the length.
fn marker_read(bytes: &[u8]) -> Result<Marker> {
    if bytes.len() < MARKER_HEAD_V2 || &bytes[..8] != MARKER_MAGIC {
        return Err(refused("not the marker of a store under a cipher"));
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    if version != MARKER_VERSION && version != MARKER_V2 {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "the marker of a store under a cipher is of version {version}, and this build \
                 reads versions {MARKER_V2} and {MARKER_VERSION}: the layout of a store under a \
                 cipher moves, and a build reads the layouts it names"
            ),
        ));
    }
    if bytes[12..16] != [0u8; 4] {
        return Err(refused(
            "the marker of a store under a cipher has something other than zeroes in its \
             reserved word: changed, or of a layout to come",
        ));
    }
    let key_id = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
    let store_id: [u8; 16] = bytes[24..40].try_into().unwrap();
    if version == MARKER_V2 {
        if bytes.len() != MARKER_LEN_V2 {
            return Err(refused("not the marker of a store under a cipher"));
        }
        return Ok(Marker {
            version,
            key_id,
            store_id,
            bound: u64::MAX,
            head: bytes[..MARKER_HEAD_V2].to_vec(),
            wrap: bytes[MARKER_HEAD_V2..].to_vec(),
        });
    }
    let len = bytes
        .get(MARKER_HEAD..MARKER_HEAD + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
        .ok_or_else(|| refused("not the marker of a store under a cipher"))?;
    if len == 0 || len > MARKER_WRAP_MAX || bytes.len() != MARKER_HEAD + 4 + len {
        return Err(refused("not the marker of a store under a cipher"));
    }
    Ok(Marker {
        version,
        key_id,
        store_id,
        bound: u64::from_le_bytes(bytes[40..48].try_into().unwrap()),
        head: bytes[..MARKER_HEAD].to_vec(),
        wrap: bytes[MARKER_HEAD + 4..].to_vec(),
    })
}

/// A marker's key id, after its form.
fn marker_key_id(bytes: &[u8]) -> Result<u64> {
    marker_read(bytes).map(|m| m.key_id)
}

/// The caller's name for the key of the store in `dir`, read without the
/// key; `None` for a directory that holds no store under a cipher.
pub fn key_id(dir: impl AsRef<Path>) -> crate::Result<Option<u64>> {
    let dir = dir.as_ref();
    match read_plain(&dir.join(MARKER)) {
        Ok(bytes) => marker_key_id(&bytes).map(Some).map_err(crate::Error::from),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(crate::Error::from(e)),
    }
}

/// The id of the store in `dir`, read without the key: what a caller holds
/// beside a mark of the store (`CipherMark`); `None` for a directory that
/// holds no store under a cipher. Drawn at random where the store is made
/// and never changed, a copy of the store's directory included.
pub fn store_id(dir: impl AsRef<Path>) -> crate::Result<Option<[u8; 16]>> {
    let dir = dir.as_ref();
    match read_plain(&dir.join(MARKER)) {
        Ok(bytes) => marker_read(&bytes)
            .map(|m| Some(m.store_id))
            .map_err(crate::Error::from),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(crate::Error::from(e)),
    }
}

/// The store's key, unwrapped from `m` by the caller's cipher `under`: a
/// refusal where the cipher does not open it, and the cipher's own failure
/// where it could not answer, in words that name the step.
fn marker_unwrap(m: &Marker, under: &DynWrap) -> Result<Key> {
    let mut key = Key::zeroed()?;
    let opened = pager::caught("unwrapped the store's key", || {
        under.unwrap(&m.wrap, &m.head, &mut key.0[..])
    })
    .map_err(|e| step_failed("could not unwrap the store's key", e))?;
    pager::secret::scrub_stack();
    if !opened {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "the cipher given does not open the store: the key is wrong, or the marker was \
             changed",
        ));
    }
    Ok(key)
}

/// The caller's cipher's failure at `step`, kept in its kind.
fn step_failed(step: &str, e: Error) -> Error {
    context(e, &format!("the caller's cipher {step}"))
}

/// The marker of this release's layout for a store of `store_id` whose key
/// is `key`, under `cipher`, with `bound` its first log file of this
/// layout: its bytes, the caller's wrap taken.
fn marker_bytes(
    cipher: &StoreCipher,
    store_id: &[u8; 16],
    bound: u64,
    key: &Key,
    step: &str,
) -> Result<Vec<u8>> {
    let head = marker_head(cipher.key_id, store_id, bound);
    let master = cipher.master()?;
    let wrap = pager::caught("wrapped the store's key", || master.wrap(&key.0[..], &head))
        .map_err(|e| step_failed(step, e))?;
    pager::secret::scrub_stack();
    if wrap.is_empty() || wrap.len() > MARKER_WRAP_MAX {
        return Err(Error::other(format!(
            "the caller's cipher {step}: it gave a wrap of {} bytes, and a marker holds one \
             of 1 to {MARKER_WRAP_MAX}",
            wrap.len()
        )));
    }
    let mut bytes = head.to_vec();
    bytes.extend_from_slice(&(wrap.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&wrap);
    Ok(bytes)
}

/// The first log file a store of v0.1.0's layout opened now writes in
/// this one's: past every log file the directory holds.
fn first_bound(dir: &Path) -> Result<u64> {
    let mut next = 0u64;
    for e in std::fs::read_dir(dir).map_err(|e| said_at(e, "listing", dir))? {
        let name = e?.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|n| n.strip_prefix("wal-"))
            .and_then(|n| n.parse::<u64>().ok().filter(|id| n == format!("{id:08}")))
        else {
            continue;
        };
        next = next.max(id.saturating_add(1));
    }
    Ok(next)
}

/// The store in `dir` handed from one of the caller's keys to another.
///
/// The store's own key is unwrapped under `from` and wrapped again under
/// `to`, the marker is written again whole with `to`'s name for its key,
/// and nothing else in the directory is touched: the files are under keys
/// of their own, wrapped under the store's, which does not change. From
/// then on the store opens under `to`, and the marker in the directory
/// does not open under `from`. Nothing is written until both the unwrap
/// and the wrap have answered: a cipher that fails at either is this
/// call's error, in words that name the step, and the directory is as it
/// was.
///
/// It is not a revocation of `from`. The store's key stays what it was, and
/// it wraps the key of every file, those written after the rewrap as well
/// as before. So whoever holds `from` and any earlier copy of the marker
/// -- a backup, a snapshot of the directory, the blocks the old marker or
/// its temporary name freed -- unwraps the store's key, and with it reads
/// the store as it is and as it will be. Until a rotation of the store's
/// own key exists (`ROADMAP.md`), a store whose old key may be known is
/// written again, key by key, into a store made under the new one.
///
/// A store open under `from`, here or elsewhere, goes on as it was -- it
/// holds its own key already -- and opens under `to` the next time. But a
/// store v0.1.0 made, which no later release has opened, is handed on only
/// while it is closed, and refused as open elsewhere where it is not: its
/// marker is written in this release's layout, which names the log file
/// this layout begins at, and a running v0.1.0 would begin that file in
/// its own.
///
/// An error says which marker stands. One of the device's before the new
/// marker has its name leaves the store under `from`. One whose words are
/// that the new marker was written and not made durable leaves it under
/// `to`, and a power loss may put it back under `from`: keep both keys, and
/// ask `cipher_key_id` which the marker names.
/// After the second kind, this asked again with the same two answers that
/// `from` is wrong; asked from `to` to `to`, it writes the marker again and
/// syncs it.
pub fn rewrap(dir: impl AsRef<Path>, from: &StoreCipher, to: &StoreCipher) -> crate::Result<()> {
    rewrap_in(dir.as_ref(), from, to)
}

fn rewrap_in(dir: &Path, from: &StoreCipher, to: &StoreCipher) -> crate::Result<()> {
    // The caller's ciphers are asked with nothing held, and the marker is
    // written only over the bytes the wrap was made from, read again
    // under the exclusion its writers share (`marker_excl`): an open of a
    // store of v0.1.0's layout writes its marker anew beside this
    // (`Vault::finish_open`), and a marker made from the one before it
    // would name another first log file of this layout than the one that
    // open has begun writing. Read again where it changed; an open writes
    // it once, so a marker that keeps changing is another's rewraps.
    for _ in 0..MARKER_TRIES {
        let read = read_plain(&dir.join(MARKER))?;
        let m = marker_read(&read)?;
        let key = marker_unwrap(&m, from.master()?)?;
        let old = m.version == MARKER_V2;
        let bound = if old { first_bound(dir)? } else { m.bound };
        let bytes = marker_bytes(
            to,
            &m.store_id,
            bound,
            &key,
            "could not wrap the store's key",
        )?;
        // The store's `LOCK` before the marker's exclusion, as an open takes
        // them, and the bound held to the log files under it.
        let _closed = if old {
            Some(super::StoreLock::take(dir)?)
        } else {
            None
        };
        let _excl = marker_excl(dir)?;
        if read_plain(&dir.join(MARKER))? == read && (!old || first_bound(dir)? == bound) {
            return replace_marker(dir, &bytes).map_err(crate::Error::from);
        }
    }
    Err(crate::Error::from(Error::other(
        "the store's marker changed under every attempt to write it again: it is being \
         handed to another key elsewhere; nothing was written",
    )))
}

/// How many times `rewrap` reads a marker that changed under it.
const MARKER_TRIES: usize = 4;

/// The exclusion the writers of a store's marker share, held to the
/// returned file's drop: an exclusive `flock` of the store's directory,
/// which names no file and outlives every marker. A rewrap runs beside an
/// open store of this layout, in this process or another, so the store's
/// `LOCK` is not it. Under it a writer reads the marker as it stands, decides, and
/// writes (`rewrap`, `Vault::finish_open`), and the one temporary name
/// has one user, the sweep that removes it among them (`Vault::sweep`).
///
/// Whoever can read the directory can take this lock, and a writer holds it
/// for as long as it takes to write one small file: it is waited for that
/// long many times over, and not for good.
fn marker_excl(dir: &Path) -> Result<OsFile> {
    let until = std::time::Instant::now() + DIR_WAIT;
    loop {
        if let Some(d) = marker_excl_now(dir)? {
            return Ok(d);
        }
        if std::time::Instant::now() >= until {
            return Err(Error::new(
                ErrorKind::WouldBlock,
                format!(
                    "the store's directory {} is locked (flock) by another process, which the \
                     writers of its marker wait for: nothing was written",
                    dir.display()
                ),
            ));
        }
        dir_looked();
    }
}

/// How long an exclusive `flock` that another holds on a store's directory is
/// waited for: by the writers of its marker (`marker_excl`), and by an open
/// (`lock_dir`).
const DIR_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// The wait of one that found it held for its next look.
fn dir_looked() {
    std::thread::sleep(std::time::Duration::from_millis(5));
}

/// `marker_excl` where it is to be had at once, `None` where another holds
/// it.
fn marker_excl_now(dir: &Path) -> Result<Option<OsFile>> {
    let d = OsFile::open(dir).map_err(|e| said_at(e, "opening", dir))?;
    match d.try_lock() {
        Ok(()) => Ok(Some(d)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(said_at(e, "locking", dir)),
    }
}

/// The marker `bytes` written whole and durable: under a temporary name,
/// synced, renamed into place, and the directory synced. By a creation,
/// in a directory that holds no store yet, or under `marker_excl`.
///
/// The directory is opened before the rename: a rewrap runs beside the open
/// store, whose own syncs of the directory may be told of the write that lost
/// the new name, and an open made after that is told of nothing.
fn write_marker(dir: &Path, bytes: &[u8]) -> Result<()> {
    let d = OsFile::open(dir).map_err(|e| said_at(e, "opening", dir))?;
    let tmp = dir.join(format!("{MARKER}.tmp"));
    {
        let mut f = create_plain(&tmp)?;
        f.write_all(bytes)
            .map_err(|e| said_at(e, "writing", &tmp))?;
        f.sync_all()
            .map_err(|e| said_at(wanted(e, SYNCS), "syncing", &tmp))?;
    }
    let marker = dir.join(MARKER);
    std::fs::rename(&tmp, &marker).map_err(|e| said_at(e, "renaming a file to", &marker))?;
    #[cfg(all(test, target_os = "linux"))]
    tests::marker_named(dir);
    d.sync_all()
        .map_err(|e| said_at(wanted(e, DIR_SYNCS), "syncing", dir))
}

/// `write_marker` over a marker that stands. The one failure after the new
/// one has its name says that it does.
fn replace_marker(dir: &Path, bytes: &[u8]) -> Result<()> {
    write_marker(dir, bytes).map_err(|e| {
        // Its sync was the directory's, whatever names a killed store left.
        mark_dir_lost(dir);
        if !read_plain(&dir.join(MARKER)).is_ok_and(|b| b == bytes) {
            return e;
        }
        let words = format!(
            "the store's new marker was written and stands, and the sync of its directory \
             failed, so a power loss may bring back the one before it: {e}"
        );
        reworded(&e, words)
    })
}

/// The words an open of a store under a cipher is refused with where it is
/// given none: where the library has the cipher, the option to give; where
/// it has not, the feature it was built without.
#[cfg(feature = "cipher")]
const MARKED_REFUSAL: &str =
    "the store is kept under a cipher and none was given (Encryption::Cipher)";
#[cfg(not(feature = "cipher"))]
const MARKED_REFUSAL: &str =
    "the store is kept under a cipher, and this build of the library has no cipher: \
     build supdb with its `cipher` feature to open it";

/// The first file in `real`, by its name, whose bytes begin as a manifest
/// slot of a store under a cipher does; none in a store in the clear.
#[cfg(feature = "cipher")]
#[cold]
fn sealed_name(real: &Path) -> Result<Option<String>> {
    let mut names: Vec<String> = std::fs::read_dir(real)
        .map_err(|e| said_at(e, "listing", real))?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort_unstable();
    for name in names {
        let mut head = Vec::new();
        open_plain(&real.join(&name))?
            .take(8)
            .read_to_end(&mut head)?;
        // The magic of either form, short of its version.
        if head == SLOT_MAGIC[..8] {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// A store opened with no cipher: refused where the directory is under
/// one, since its files would read as damage, or as nothing.
pub(crate) fn refuse_marked(dir: &Path) -> Result<()> {
    if dir.join(MARKER).exists() {
        return Err(Error::new(ErrorKind::PermissionDenied, MARKED_REFUSAL));
    }
    Ok(())
}

// ---------------------------------------------------------------- files --

/// What an envelope holds: a segment, or one of the two files derived from
/// a segment and kept beside it under its token and its key.
///
/// The discriminants are the kinds' bytes in an envelope's context, and
/// part of the layout (`MARKER_VERSION`).
#[cfg(feature = "cipher")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Kind {
    Seg = 0,
    /// The segment's ordered index, `x-<token>.o`.
    Ord = 1,
    /// The segment's compact form (`zfile`), `x-<token>.z`.
    Form = 2,
}

#[cfg(feature = "cipher")]
impl Kind {
    /// The kind's byte in an envelope's context (`Disk::context`): its
    /// discriminant, which is the layout's.
    #[cfg(feature = "cipher")]
    fn byte(self) -> u8 {
        self as u8
    }

    #[cfg(feature = "cipher")]
    fn suffix(self) -> &'static str {
        match self {
            Kind::Seg => "",
            Kind::Ord => ".o",
            Kind::Form => ".z",
        }
    }
}

/// Where a kept file's envelope is, and the key it is under.
#[cfg(feature = "cipher")]
#[derive(Clone)]
struct Disk {
    token: Token,
    wrapped: Wrapped,
    /// The segment the token names, or which of the files beside it.
    kind: Kind,
}

#[cfg(feature = "cipher")]
impl Disk {
    #[cfg(feature = "cipher")]
    fn name(&self) -> String {
        disk_name(&self.token, self.kind)
    }

    /// The name it is written under before it has its own
    /// (`Vault::env_named`).
    #[cfg(feature = "cipher")]
    fn tmp_name(&self) -> String {
        format!("{}{ENVELOPE_TMP}", self.name())
    }

    /// What the envelope is bound to beside its own bytes
    /// (`crypt::encrypt_for`): which file of the store it is, its kind and
    /// its token. A segment, its ordered index and its form file are under
    /// one key, and this is what keeps one from opening as another, or as
    /// a file of another segment's.
    #[cfg(feature = "cipher")]
    fn context(&self) -> [u8; 17] {
        envelope_context(&self.token, self.kind)
    }
}

#[cfg(feature = "cipher")]
fn envelope_context(token: &Token, kind: Kind) -> [u8; 17] {
    let mut c = [0u8; 17];
    c[0] = kind.byte();
    c[1..].copy_from_slice(token);
    c
}

#[cfg(feature = "cipher")]
fn disk_name(token: &Token, kind: Kind) -> String {
    let mut s = String::with_capacity(36);
    s.push_str("x-");
    for b in token {
        s.push_str(&format!("{b:02x}"));
    }
    s.push_str(kind.suffix());
    s
}

/// The name an envelope is written under before it has its own
/// (`Vault::persist_form`), which a crash leaves for the sweep.
#[cfg(feature = "cipher")]
const ENVELOPE_TMP: &str = ".tmp";

/// Whether `name` is one an envelope stands under while it is written
/// (`persist_form`) or copied (`copy_held`): a crash's where an open finds
/// it, and nobody's.
#[cfg(feature = "cipher")]
fn envelope_temp(name: &str) -> bool {
    name == HELD_ENVELOPE
        || name
            .strip_suffix(ENVELOPE_TMP)
            .is_some_and(|n| disk_parse(n).is_some())
}

/// The token and kind an envelope's name carries, or nothing for a name
/// that is not one.
#[cfg(feature = "cipher")]
fn disk_parse(name: &str) -> Option<(Token, Kind)> {
    let rest = name.strip_prefix("x-")?;
    let (hex, kind) = if let Some(h) = rest.strip_suffix(".o") {
        (h, Kind::Ord)
    } else if let Some(h) = rest.strip_suffix(".z") {
        (h, Kind::Form)
    } else {
        (rest, Kind::Seg)
    };
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut token = [0u8; 16];
    for (i, t) in token.iter_mut().enumerate() {
        *t = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some((token, kind))
}

/// One of the store's files.
///
/// `mem` is the memory file a writer is writing or has written, and it is
/// held until the file has its envelope. `disk` is the envelope in the
/// directory, once written or found. `page` is the file as it is read
/// (`pager::Paged`): made at the first map, or when the envelope is
/// written, from the memory file where the cache has room for it and from
/// the envelope alone where it has not. A file with its envelope has no
/// memory file: its plaintext is the cache's, to hold and to give back.
#[cfg(feature = "cipher")]
#[derive(Clone, Default)]
pub(crate) struct Entry {
    /// Held as one description by every party holding it -- a name, a
    /// writer's mapping (`Mapped`), a job writing its envelope -- so that
    /// a crash closes it for all of them (`crash`).
    mem: Option<Arc<Descriptor>>,
    page: Option<Arc<Paged>>,
    disk: Option<Disk>,
}

#[cfg(feature = "cipher")]
impl Entry {
    /// Whether the file is still the memory file `mem`.
    fn over_mem(&self, mem: &Arc<Descriptor>) -> bool {
        self.mem.as_ref().is_some_and(|m| Arc::ptr_eq(m, mem))
    }
}

/// The store's files by the engine's names for them, and those names again
/// by the envelope each file is in: an open asks after the envelope of every
/// segment it reads and of every file in the directory, and a walk of the
/// table for each is the square of the store's segments. A walk (`iter`,
/// `each`) is for what comes once a file written, and counts itself.
#[cfg(feature = "cipher")]
#[derive(Default)]
struct Table {
    names: HashMap<String, Entry>,
    /// The names over each envelope, by its token and its kind's byte. Every
    /// entry's `disk` is set through `insert` and `kept`, which keep this.
    over: HashMap<(Token, u8), Vec<String>>,
    /// The entries looked at past the one a name gives.
    looked: std::cell::Cell<u64>,
}

#[cfg(feature = "cipher")]
impl Table {
    fn get(&self, name: &str) -> Option<&Entry> {
        self.names.get(name)
    }

    fn contains_key(&self, name: &str) -> bool {
        self.names.contains_key(name)
    }

    fn insert(&mut self, name: String, e: Entry) {
        self.remove(&name);
        if let Some(d) = &e.disk {
            let over = self.over.entry((d.token, d.kind.byte())).or_default();
            over.push(name.clone());
        }
        self.names.insert(name, e);
    }

    fn remove(&mut self, name: &str) -> Option<Entry> {
        let e = self.names.remove(name)?;
        if let Some(d) = &e.disk {
            let at = (d.token, d.kind.byte());
            if let Some(over) = self.over.get_mut(&at) {
                over.retain(|n| n != name);
                if over.is_empty() {
                    self.over.remove(&at);
                }
            }
        }
        Some(e)
    }

    /// The file `name` names, still the memory file `mem`, in the envelope
    /// `disk` from here on. Whether it is still that file.
    fn kept(&mut self, name: &str, mem: &Arc<Descriptor>, disk: &Disk) -> bool {
        let still = self.names.get(name).filter(|e| e.over_mem(mem));
        let Some(mut e) = still.cloned() else {
            return false;
        };
        e.disk = Some(disk.clone());
        self.insert(name.to_string(), e);
        true
    }

    /// The names over the envelope `disk` names.
    fn over(&self, disk: &Disk) -> &[String] {
        let names = self
            .over
            .get(&(disk.token, disk.kind.byte()))
            .map_or(&[][..], Vec::as_slice);
        self.looked.set(self.looked.get() + names.len() as u64);
        names
    }

    /// The view one of those names has already.
    fn view_over(&self, disk: &Disk) -> Option<Arc<Paged>> {
        let mut names = self.over(disk).iter();
        names.find_map(|n| self.names.get(n)?.page.clone())
    }

    /// `page` given to each of those names that has neither a view nor a
    /// memory file.
    fn view(&mut self, disk: &Disk, page: &Arc<Paged>) {
        for n in self.over(disk).to_vec() {
            let e = self.names.get_mut(&n);
            if let Some(e) = e.filter(|e| e.mem.is_none() && e.page.is_none()) {
                e.page = Some(page.clone());
            }
        }
    }

    /// The views those names have, taken from them.
    fn views_let_go(&mut self, disk: &Disk) -> Vec<Arc<Paged>> {
        let names = self.over(disk).to_vec();
        let page = |n: String| self.names.get_mut(&n)?.page.take();
        names.into_iter().filter_map(page).collect()
    }

    fn iter(&self) -> impl Iterator<Item = (&String, &Entry)> {
        self.looked.set(self.looked.get() + self.names.len() as u64);
        self.names.iter()
    }

    /// Whether `over` says what a walk of the entries does.
    fn indexed(&self) -> bool {
        let held = |(n, e): (&String, &Entry)| {
            e.disk.as_ref().is_none_or(|d| {
                let over = self.over.get(&(d.token, d.kind.byte()));
                over.is_some_and(|o| o.iter().filter(|x| *x == n).count() == 1)
            })
        };
        let kept = self.names.values().filter(|e| e.disk.is_some()).count();
        self.names.iter().all(held) && self.over.values().map(Vec::len).sum::<usize>() == kept
    }

    /// `f` over every entry, whose `disk` it leaves alone.
    fn each(&mut self, f: impl FnMut(&mut Entry)) {
        self.looked.set(self.looked.get() + self.names.len() as u64);
        self.names.values_mut().for_each(f);
    }
}

/// The names of the envelopes kept beside the segment's under `token`,
/// which a store makes again where they are missing: its ordered index's
/// and its form file's.
#[cfg(feature = "cipher")]
fn riders(token: &[u8; 16]) -> [String; 2] {
    [disk_name(token, Kind::Ord), disk_name(token, Kind::Form)]
}

/// Whether `name` is one plain file of a directory, safe to join to the
/// directory's path: a single component that is neither `.` nor `..` and
/// holds no separator, so `dir.join(name)` names a file of `dir` and never
/// one above or beside it. Every name the engine makes for itself is one;
/// a name is only ever otherwise where it was read from bytes someone
/// outside the store wrote under a checksum they could compute -- a
/// manifest slot, a one-file store's table of extents -- so each parser of
/// those bytes holds every name it reads to this before the name is joined
/// to a path (`db::manifest_parse`, `db::onefile::One::parse`). A name
/// that fails it is damage, not a file, and refuses the slot or the table.
/// Checked with `Path::components` so the verdict is the platform's: a
/// Windows drive or UNC prefix, a Unix root, a parent reference, each
/// leaves the one normal component this asks for absent or unequal.
pub(crate) fn plain_name(name: &str) -> bool {
    use std::path::{Component, Path};
    let mut c = Path::new(name).components();
    matches!(c.next(), Some(Component::Normal(n)) if n.as_encoded_bytes() == name.as_bytes())
        && c.next().is_none()
}

/// Whether `name` is a file whose bytes the engine seals itself, record by
/// record or slot by slot, and which therefore lives in the directory as
/// it is: the log, a retired log file kept to be the next one
/// (`Options::recycle_wal`), and the manifest; and the mark of a lost
/// directory sync, which has none. Every other name is kept in memory and
/// reaches the directory as an envelope, a name nobody thought of included.
fn passes(name: &str) -> bool {
    name.starts_with("wal-")
        || name.starts_with("spare-")
        || name.starts_with("manifest")
        || name == DIR_LOST_MARK
}

/// What a store under a cipher counts of its own work.
#[cfg(feature = "cipher")]
#[derive(Default)]
pub(crate) struct Counts {
    /// Envelopes written, and the plaintext bytes in them.
    pub(crate) persisted: AtomicU64,
    pub(crate) persisted_bytes: AtomicU64,
    /// Files whose plaintext the cache took whole from their writer, and
    /// files it left to be read from their envelopes.
    pub(crate) adopted: AtomicU64,
    pub(crate) left: AtomicU64,
    /// Envelopes no manifest named, removed at the open.
    pub(crate) swept: AtomicU64,
    /// Segments whose envelope a manifest's own call wrote, no seal, run
    /// or merge having written it where it finished the file.
    pub(crate) late: AtomicU64,
    pub(crate) expected: AtomicU64,
    /// Form files whose segment no longer stood under the name their
    /// build was handed when the build came to write their envelope: the
    /// segment promoted and renamed under the build (`persist_form`).
    pub(crate) forms_renamed: AtomicU64,
    /// Records an open's walk of a sealed log took past one that failed
    /// its check (`LogCipher::open_past`).
    pub(crate) looked_past: AtomicU64,
}

/// A segment's identity, which a promotion's rename keeps: the id and the
/// covered sequence its name carries, as its ordered index's name is made
/// of them (`Db::ord_name_for`).
#[cfg(feature = "cipher")]
fn seg_ident(name: &str) -> Option<String> {
    crate::db::Db::ord_name_for(name)
}

/// A store under a cipher: its directory, its key, and its files.
#[cfg(feature = "cipher")]
pub(crate) struct Vault {
    /// The directory the envelopes, the log and the manifest are in.
    real: PathBuf,
    /// The directory the engine is given: the marker's path.
    decoy: PathBuf,
    /// The store's own key, from which each wrap's key is derived
    /// (`sealer`).
    store_key: Key,
    /// The cipher under the store's key itself, made where a wrap or a
    /// slot of v0.1.0's form is first read.
    store_v2: std::sync::OnceLock<SecretAead>,
    /// The marker as of this release, where the store's is of v0.1.0's,
    /// wrapped where the store was opened and written once the open has
    /// decided (`finish_open`).
    owed_marker: Mutex<Option<(Vec<u8>, Vec<u8>)>>,
    /// The store's id, as its marker names it.
    store_id: [u8; 16],
    /// The first log file of this layout (`log_bound`).
    bound: AtomicU64,
    /// The log's place at each freeze no slot covers yet, and at the last
    /// one does: what a slot says of where the log goes on
    /// (`seal_manifest`).
    places: Mutex<Places>,
    data: Arc<Maker>,
    files: Mutex<Table>,
    /// One persist at a time: two would write one file twice.
    persisting: Mutex<()>,
    /// The memory files their writer has mapped for itself (`Mapped`).
    /// Taken after `files` where both are.
    mapped: Mutex<Vec<MappedFile>>,
    /// The cache the store's files are read through.
    pager: Arc<Pager>,
    /// Whether that cache follows the platform's room, which the stores
    /// of a process that do share (`PlatformRoom`).
    follows: bool,
    /// What the store's writers have said is coming, which the room its
    /// cache follows has as well (`Coming`).
    coming: Arc<Coming>,
    /// The table of the store's data file, where the store is kept in one
    /// (`Options::one_file`): every envelope is a file of that table and
    /// none is a file of the directory's (`keep_in`).
    one: std::sync::OnceLock<Arc<One>>,
    pub(crate) counts: Counts,
}

/// A store's vault as the engine holds it: shared under the cipher, and a
/// type nothing makes in a build without it (`cipher`), so that every
/// branch on one is a branch the compiler removes.
#[cfg(feature = "cipher")]
pub(crate) type VaultArc = Arc<Vault>;
#[cfg(not(feature = "cipher"))]
pub(crate) type VaultArc = Vault;

/// Whether two of the engine's holds on a vault are one vault.
#[cfg(feature = "cipher")]
fn same_vault(a: &VaultArc, b: &VaultArc) -> bool {
    Arc::ptr_eq(a, b)
}

/// No build without the cipher has a vault (`cipher`).
#[cfg(not(feature = "cipher"))]
#[derive(Clone, Debug)]
pub(crate) enum Vault {}

#[cfg(feature = "cipher")]
impl Vault {
    pub(crate) fn real(&self) -> &PathBuf {
        &self.real
    }
    pub(crate) fn decoy(&self) -> &PathBuf {
        &self.decoy
    }
    pub(crate) fn mapped(&self) -> &Mutex<Vec<MappedFile>> {
        &self.mapped
    }
    pub(crate) fn follows(&self) -> bool {
        self.follows
    }
    pub(crate) fn coming(&self) -> &Arc<Coming> {
        &self.coming
    }
}

#[cfg(not(feature = "cipher"))]
impl Vault {
    pub(crate) fn store_id(&self) -> [u8; 16] {
        match *self {}
    }
    pub(crate) fn adopt_ords(&self, _segs: &[(String, Option<String>)]) {
        match *self {}
    }
    pub(crate) fn beside<'a>(&self, _segs: impl Iterator<Item = &'a str>) -> Vec<String> {
        match *self {}
    }
    pub(crate) fn companion(&self, _seg: &str, _form: &str) -> bool {
        match *self {}
    }
    pub(crate) fn counts(&self) -> CipherCounts {
        match *self {}
    }
    pub(crate) fn finish_open(&self) -> Result<()> {
        match *self {}
    }
    pub(crate) fn note_place(&self, _seq: u64, _place: Place) {
        match *self {}
    }
    pub(crate) fn holds_segments(&self) -> Result<bool> {
        match *self {}
    }
    pub(crate) fn keep_in(&self, _one: Arc<One>) {
        match *self {}
    }
    pub(crate) fn names(&self) -> Result<Vec<String>> {
        match *self {}
    }
    pub(crate) fn one(&self) -> Option<&Arc<One>> {
        match *self {}
    }
    pub(crate) fn persist(
        &self,
        _pairs: &[(String, Option<String>)],
        _named: bool,
    ) -> Result<Vec<FileKey>> {
        match *self {}
    }
    pub(crate) fn persist_form(
        &self,
        _seg: &str,
        _form: &str,
        _cold: Option<&dyn Fn() -> bool>,
    ) -> Result<(bool, Dropped)> {
        match *self {}
    }
    pub(crate) fn persist_with(
        &self,
        _pairs: &[(String, Option<String>)],
        _named: bool,
        _dir_sync: bool,
    ) -> Result<Vec<FileKey>> {
        match *self {}
    }
    pub(crate) fn real_dir(&self) -> &Path {
        match *self {}
    }
    pub(crate) fn remove(&self, _name: &str) -> Result<()> {
        match *self {}
    }
    pub(crate) fn sweep(&self) -> Result<usize> {
        match *self {}
    }
    pub(crate) fn sweep_due(&self) -> bool {
        match *self {}
    }
    pub(crate) fn name_alone(&self, _name: &str, _kept: &dyn Fn(&str) -> bool) -> bool {
        match *self {}
    }
    pub(crate) fn unmapped(&self, _mem: &Arc<Descriptor>) {
        match *self {}
    }
    pub(crate) fn real(&self) -> &PathBuf {
        match *self {}
    }
    pub(crate) fn decoy(&self) -> &PathBuf {
        match *self {}
    }
    pub(crate) fn pager(&self) -> &pager::PagerRef {
        match *self {}
    }
    #[cfg(feature = "cipher")]
    pub(crate) fn coming(&self) -> &Arc<Coming> {
        match *self {}
    }
}

/// A memory file with mappings of its own outside the cache: an ordered
/// run's, which the run's table reads its committed records through
/// (`db::RunMap`). The cache's view of a file is a mapping of the same
/// memory, and what the cache gives back it takes out of that memory, so
/// while a mapping here stands the file is not the cache's to give back.
#[cfg(feature = "cipher")]
pub(crate) struct MappedFile {
    /// The memory file, kept open: its identity for as long as it is
    /// mapped.
    mem: Arc<Descriptor>,
    /// The mappings over it.
    maps: usize,
    /// The view of it that waits for its envelope behind it, and the
    /// envelope: a file that got its envelope while it was mapped, to be
    /// the cache's to give back once the last mapping has gone.
    owed: Option<(Arc<Paged>, Disk)>,
}

/// What a mapping of a file being written holds on the file
/// (`open_mapped`): nothing for a plain store's. Under a cipher the file
/// is a memory file, which the store's cache will take for its own view
/// once the file has its envelope and give back by the megabyte, out of
/// the memory this mapping reads; dropped with the mapping, this is what
/// says the mapping has gone.
pub(crate) struct Mapped(Option<(VaultArc, Arc<Descriptor>)>);

impl Mapped {
    /// A mapping of the file this holds, under a cipher, asked to be left
    /// out of a core file: it reads the file's plaintext. Nothing for a
    /// plain store's, whose file is on the device as it is.
    pub(crate) fn keep_out_of_core(&self, map: &memmap2::Mmap) {
        if self.0.is_some() {
            keep_out_of_core(map.as_ptr(), map.len());
        }
    }
}

/// `len` bytes mapped at `at`, which hold plaintext, asked to be left out
/// of a core file (`MADV_DONTDUMP`): asked and not checked, as the cache's
/// views are, since a kernel without the advice dumps what it would have.
pub(crate) fn keep_out_of_core(at: *const u8, len: usize) {
    #[cfg(target_os = "linux")]
    if len > 0 {
        // SAFETY: advice over a mapping the caller holds; it changes what
        // a dump takes and nothing a read sees.
        unsafe {
            libc::madvise(at.cast_mut().cast(), len, libc::MADV_DONTDUMP);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (at, len);
}

impl Drop for Mapped {
    fn drop(&mut self) {
        if let Some((v, mem)) = self.0.take() {
            v.unmapped(&mem);
        }
    }
}

/// What a store's writers have said is on its way into its memory files
/// (`expect`): a file and the bytes it is to hold. A file being written is
/// memory the kernel cannot take back and no count of the cache has, and
/// the platform's reading sees it a page at a time, as it is written: a
/// merge's output, sixty megabytes in a fifth of a second, landed on a
/// cache steered to within its margin of the limit, with the merge's own
/// arrays and the output's form file beside it, and the store was killed
/// before two readings of its room had passed. Said where the file is
/// opened, the bytes still to come are out of the room from then, and the
/// cache gives way ahead of them.
#[cfg(feature = "cipher")]
#[derive(Default)]
pub(crate) struct Coming {
    files: Mutex<Vec<(std::sync::Weak<Descriptor>, u64)>>,
    /// Every byte announced, ever: what the cache gives way to at once,
    /// between two readings of its room (`Room::claimed`).
    said: AtomicU64,
}

#[cfg(feature = "cipher")]
impl Coming {
    /// `mem` is to hold `bytes`. The files no writer holds any more go here
    /// as well as at a reading (`bytes`): a cache of a stated size reads no
    /// room, and the list was then of every file the store ever wrote.
    #[cfg(feature = "cipher")]
    fn expect(&self, mem: &Arc<Descriptor>, bytes: u64) {
        let mut c = lock(&self.files);
        c.retain(|(f, _)| f.strong_count() > 0);
        c.push((Arc::downgrade(mem), bytes));
        drop(c);
        self.said.fetch_add(bytes, Ordering::Relaxed);
    }

    /// The bytes still to come: what each file was said to be, less what
    /// it holds, over the files still in a writer's hands. A file with
    /// its envelope is the cache's own, and one removed is nobody's:
    /// either way its memory file has gone from the table, and with the
    /// last writer's handle from here.
    #[cfg(feature = "cipher")]
    fn bytes(&self) -> u64 {
        self.sums().1
    }

    /// What the files still in a writer's hands are to hold, and the part
    /// of it still to come (`bytes`).
    pub(crate) fn sums(&self) -> (u64, u64) {
        let mut c = lock(&self.files);
        c.retain(|(f, _)| f.strong_count() > 0);
        c.iter()
            .filter_map(|(f, want)| {
                let len = f.upgrade()?.metadata().ok()?.len();
                Some((len.max(*want), want.saturating_sub(len)))
            })
            .fold((0, 0), |(a, c), (all, left)| (a + all, c + left))
    }
}

/// The room a store's cache follows where its cipher names no size: the
/// platform's, or in its place the one a caller's statement leaves
/// (`StoreCipher::within`) or a test handed it (`StoreCipher::cache_room`),
/// less what the store's writers have said is coming (`Coming`).
#[cfg(feature = "cipher")]
struct PlatformRoom(Option<StoreRoom>, Arc<Coming>);

#[cfg(feature = "cipher")]
impl super::pager::Room for PlatformRoom {
    fn read(&self, who: &Pager, within: std::time::Duration) -> Option<Seen> {
        // Before what is coming is read, so that a file announced between
        // the two is taken off twice until the next reading and never not.
        let said = self.1.said.load(Ordering::Relaxed);
        let mut seen = match &self.0 {
            Some((_, room)) => Seen {
                at: std::time::Instant::now(),
                claimed: 0,
                room: room(who.held())?,
            },
            None => READINGS.share(who, within, &mut PlatformRoom::platform)?,
        };
        seen.claimed = seen.claimed.saturating_add(said);
        // Less what this store's own writers have said is coming: each
        // store's off its own share.
        seen.room = seen.room.saturating_sub(self.1.bytes());
        Some(seen)
    }
    fn floor(&self) -> u64 {
        match &self.0 {
            Some((least, _)) => *least,
            None => room_floor(PLATFORM_LIMIT.load(Ordering::Relaxed)),
        }
    }
    /// What the cache gives way to at once: this store's announcements,
    /// and beside the platform's room the buffers the process has mapped
    /// -- none of those with a room stated or a test's, since they are every
    /// store's in the process, and beside a room that is one store's alone
    /// they took its budget to nothing whenever another store mapped a
    /// table.
    fn claimed(&self) -> u64 {
        let said = self.1.said.load(Ordering::Relaxed);
        match &self.0 {
            Some(_) => said,
            None => super::zfile::buffers_mapped().saturating_add(said),
        }
    }
}

#[cfg(feature = "cipher")]
impl PlatformRoom {
    /// The platform read now, for the caches `followers` lists, or for
    /// `who` alone where none is registered: a store reads its room before
    /// it is.
    #[cfg(feature = "cipher")]
    fn platform(who: &Pager) -> Option<Taken> {
        let (at, claimed) = (std::time::Instant::now(), super::zfile::buffers_mapped());
        let caches = followers();
        let held: Vec<_> = caches
            .iter()
            .map(|p| (Arc::downgrade(p), p.held()))
            .collect();
        let all = match held.is_empty() {
            true => who.held(),
            false => held.iter().map(|&(_, h)| h).sum(),
        };
        let (slack, limit) = super::zfile::unreclaimable_slack(all)?;
        PLATFORM_LIMIT.store(limit, Ordering::Relaxed);
        PLATFORM_ROOMS.fetch_add(1, Ordering::Relaxed);
        if room_traced() {
            trace_room(slack);
        }
        let r = Reading {
            at,
            claimed,
            slack,
            held,
        };
        Some((r, caches))
    }
}

/// The readings of the platform's room taken by this process.
#[cfg(feature = "cipher")]
static PLATFORM_ROOMS: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "cipher")]
pub(crate) fn platform_rooms() -> u64 {
    PLATFORM_ROOMS.load(Ordering::Relaxed)
}

/// One reading of the platform's room, which is the process's, with what
/// each cache that follows it held then.
#[cfg(feature = "cipher")]
struct Reading {
    at: std::time::Instant,
    /// The buffers the process had mapped (`Room::claimed`).
    claimed: u64,
    /// How much more the process might hold (`zfile::unreclaimable_slack`).
    slack: i64,
    held: Vec<(std::sync::Weak<Pager>, u64)>,
}

#[cfg(feature = "cipher")]
impl Reading {
    /// What the reading leaves a cache that held `held` at it: every cache
    /// that follows the platform's room takes an equal share of what is left
    /// of it, so what the cache held, and its share of how much more the
    /// process might hold, or less by its share of what had to go.
    fn leaves(&self, held: u64) -> Seen {
        let sharing = i64::try_from(self.held.len()).unwrap_or(i64::MAX).max(1);
        let room = i64::try_from(held)
            .unwrap_or(i64::MAX)
            .saturating_add(self.slack / sharing);
        Seen {
            room: u64::try_from(room).unwrap_or(0),
            at: self.at,
            claimed: self.claimed,
        }
    }
}

/// A reading, and the caches that followed the room when it was taken.
#[cfg(feature = "cipher")]
type Taken = (Reading, Vec<Arc<Pager>>);

/// The last reading of the platform's room, for every cache of the process
/// that follows it. A reading is of every such cache, so one for each cache
/// each time would cost a process the square of its stores; and each cache still
/// comes for its own, and takes no other's word that the room has moved.
///
/// The lock is held to look and to keep, never while the platform is read: a
/// reading waits for the lists it is taken of, and a `fork` takes this lock
/// before those (`hold_registered`).
#[cfg(feature = "cipher")]
struct Readings(Mutex<Last>);

#[cfg(feature = "cipher")]
struct Last {
    reading: Option<Reading>,
    /// When the reading being taken was begun; none where none is.
    begun: Option<std::time::Instant>,
}

#[cfg(feature = "cipher")]
static READINGS: Readings = Readings::new();

#[cfg(feature = "cipher")]
impl Readings {
    const fn new() -> Readings {
        Readings(Mutex::new(Last {
            reading: None,
            begun: None,
        }))
    }

    /// What the last reading leaves the cache `who`, where it is less than
    /// `within` old and counted the cache, and what a new one by `read` does
    /// otherwise. A cache that comes while another's reading is taken has
    /// the last one still, less than twice `within` old: each that came
    /// would take one of its own. A reading begun `within` ago is waited on
    /// no more, as whoever began it may have ended without it.
    fn share(
        &self,
        who: &Pager,
        within: std::time::Duration,
        read: &mut dyn FnMut(&Pager) -> Option<Taken>,
    ) -> Option<Seen> {
        // A cache is known by its place, which a `Weak` to it keeps from
        // being another's.
        let counted = |r: &Reading| {
            let at = r.held.iter().find(|(p, _)| std::ptr::eq(p.as_ptr(), who));
            at.map(|&(_, held)| r.leaves(held))
        };
        let mut last = lock(&self.0);
        let begun = last.begun.is_some_and(|b| b.elapsed() < within);
        let old = within.saturating_mul(1 + u32::from(begun));
        let young = last.reading.as_ref().filter(|r| r.at.elapsed() < old);
        if let Some(seen) = young.and_then(counted) {
            return Some(seen);
        }
        last.begun = Some(std::time::Instant::now());
        drop(last);
        let taken = read(who);
        let mut last = lock(&self.0);
        last.begun = None;
        // The caches are let go of past the lock: one may be the last hold
        // on its cache, whose evictor may be waiting here.
        let (r, _caches) = taken?;
        let seen = counted(&r).unwrap_or_else(|| r.leaves(who.held()));
        if last.reading.as_ref().is_none_or(|l| l.at <= r.at) {
            last.reading = Some(r);
        }
        drop(last);
        Some(seen)
    }
}

/// The caches that follow the platform's room: the open stores', and those
/// of the stores closed under a handle that reads on through one.
#[cfg(feature = "cipher")]
fn followers() -> Vec<Arc<Pager>> {
    let reg = door_lock(&REGISTRY, "the door's stores under a cipher");
    let mut left = lock(&LEFT);
    left.retain(|p| p.strong_count() > 0);
    let left = left.iter().filter_map(std::sync::Weak::upgrade);
    reg.iter()
        .filter(|v| v.follows())
        .map(|v| v.pager().clone())
        .chain(left.filter(|p| p.used()))
        .collect()
}

/// Whether the room's readings are traced (`SUPDB_PAGER_TRACE`), read
/// once, under the tests' seams alone (`testing`).
#[cfg(feature = "cipher")]
#[cfg(feature = "testing")]
fn room_traced() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SUPDB_PAGER_TRACE").is_some())
}

#[cfg(feature = "cipher")]
#[cfg(not(feature = "testing"))]
const fn room_traced() -> bool {
    false
}

/// `SUPDB_PAGER_TRACE=1`: what the plaintext a process holds under its
/// ciphers is made of, a `pagertrace` line on stderr from a cache's
/// reading of its room, ten a second at the most. The time on the clock
/// the suite's phase marks are on (`SUPDB_LAG_MARK`) and the slack the
/// room was drawn from, mebibytes; and for each store under a cipher what
/// its cache holds, what of that is files with no envelope yet, its
/// budget and the evictor's passes, stalls and waits, then its memory
/// files -- the ones being written, which no count of the cache has, and
/// the ones a reader has a view of -- with the largest by name. The
/// group's own memory by kind is `scripts/groupmem.py`'s, on the same
/// clock.
///
/// A process killed under a bound is read from this beside the group's
/// memory by kind (`scripts/groupmem.py`) and its threads' stacks at the
/// limit (`scripts/stallwatch.py`): the cache's own counts see nothing
/// of a file until it has a view or an envelope, and the evictor reads
/// its room at every turn, so a trace that stops while the store runs is
/// the evictor inside one pass's wait for a reader -- which is how the
/// close's pin was found (`Db::drop`).
#[cfg(feature = "cipher")]
fn trace_room(slack: i64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the monotonic clock read into a timespec of this frame.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    let ms = ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000;
    let last = LAST.load(Ordering::Relaxed);
    if ms < last + 100
        || LAST
            .compare_exchange(last, ms, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    let mib = |v: u64| v >> 20;
    let mut line = format!(
        "pagertrace {}.{:03} slack {}",
        ms / 1000,
        ms % 1000,
        slack >> 20
    );
    for v in door_lock(&REGISTRY, "the door's stores under a cipher").iter() {
        let c = v.pager().counts();
        line.push_str(&format!(
            " | held {} unbacked {} budget {} passes {} stalls {} kept {} waited_ms {}",
            mib(c.held),
            mib(v.pager().unbacked()),
            mib(c.budget),
            c.passes,
            c.stalls,
            c.kept,
            c.waited_us / 1000
        ));
        // Each memory file once, by the name it was first met under.
        let mut seen: Vec<(*const Descriptor, &str, u64, bool)> = Vec::new();
        let files = v.files();
        for (name, e) in files.iter() {
            let Some(mem) = &e.mem else { continue };
            let at = Arc::as_ptr(mem);
            if seen.iter().any(|s| s.0 == at) {
                continue;
            }
            let len = mem.metadata().map_or(0, |m| m.len());
            seen.push((at, name.as_str(), len, e.page.is_some()));
        }
        let sum = |viewed: bool| -> (usize, u64) {
            let of = seen.iter().filter(|s| s.3 == viewed);
            (of.clone().count(), of.map(|s| s.2).sum())
        };
        let (wn, wb) = sum(false);
        let (vn, vb) = sum(true);
        line.push_str(&format!(
            " | writing {wn} {} viewed {vn} {} mapped {} coming {}",
            mib(wb),
            mib(vb),
            lock(v.mapped()).len(),
            mib(v.coming().bytes())
        ));
        // The views, by the first field of the name each was met under,
        // for what the cache holds present of each kind of file.
        let views: Vec<(String, Arc<Paged>)> = files
            .iter()
            .filter_map(|(name, e)| {
                let field = name.split('-').next().unwrap_or(name).to_string();
                e.page.clone().map(|p| (field, p))
            })
            .collect();
        seen.sort_by_key(|s| std::cmp::Reverse(s.2));
        for (_, name, len, viewed) in seen.iter().take(6) {
            let short: String = name.chars().take(28).collect();
            line.push_str(&format!(
                " {short}{}={}",
                if *viewed { "*" } else { "" },
                mib(*len)
            ));
        }
        drop(seen);
        drop(files);
        // What the cache holds present by that field: whether the
        // plaintext held is what the reads ask for.
        let mut by: Vec<(String, u64, u64)> = Vec::new();
        for (field, p) in &views {
            let (held, given) = (p.held_bytes(), p.given_bytes());
            match by.iter_mut().find(|(f, _, _)| f == field) {
                Some((_, b, g)) => {
                    *b += held;
                    *g += given;
                }
                None => by.push((field.clone(), held, given)),
            }
        }
        for (field, given) in v.pager().given_gone() {
            match by.iter_mut().find(|(f, _, _)| *f == field) {
                Some((_, _, g)) => *g += given,
                None => by.push((field, 0, given)),
            }
        }
        by.sort();
        line.push_str(" | present");
        for (field, held, _) in &by {
            line.push_str(&format!(" {field} {}", mib(*held)));
        }
        // And what the evictor has given back of each kind over the
        // budget, the files since dropped among them: what the budget took.
        line.push_str(" | given");
        for (field, _, given) in &by {
            line.push_str(&format!(" {field} {}", mib(*given)));
        }
    }
    eprintln!("{line}");
}

/// The least a cache that follows the platform's room is given: sixty-four
/// mebibytes, or an eighth of the limit where that is less. A least the
/// limit does not hold beside the tables and a merge's output is one the
/// cache keeps while the process is killed for it.
#[cfg(feature = "cipher")]
fn room_floor(limit: u64) -> u64 {
    (64 << 20).min(limit / 8)
}

/// The limit the platform's room was last read under (`room_floor`).
#[cfg(feature = "cipher")]
static PLATFORM_LIMIT: AtomicU64 = AtomicU64::new(u64::MAX);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `lock` of a lock every store's file operations take, by a thread of the
/// normal scheduling class (`onefile::idle_class_refused`): `what` names it.
fn door_lock<'a, T>(m: &'a Mutex<T>, what: &str) -> MutexGuard<'a, T> {
    onefile::idle_class_refused(what);
    lock(m)
}

/// The stores open in this process whose files the door finds somewhere
/// other than under their names in a directory: the stores under a cipher,
/// found by the directory each gave its engine (`REGISTRY`), and the stores
/// kept in one file, found by their own (`ONES`). The count is of both and
/// is read first, so a process with neither pays a load a file operation.
static VAULTS: AtomicUsize = AtomicUsize::new(0);
static REGISTRY: Mutex<Vec<VaultArc>> = Mutex::new(Vec::new());

/// The caches of stores closed under a handle, which follow the platform's
/// room as they did (`Held`'s drop, `followers`). Taken under `REGISTRY`.
#[cfg(feature = "cipher")]
static LEFT: Mutex<Vec<std::sync::Weak<Pager>>> = Mutex::new(Vec::new());
static ONES: Mutex<Vec<Arc<One>>> = Mutex::new(Vec::new());

/// The registrations held across a `fork` (`db::forked`), so that the
/// child's copy of each list is a whole one and its locks are free.
pub(crate) struct Registered(
    MutexGuard<'static, Vec<VaultArc>>,
    MutexGuard<'static, Vec<Arc<One>>>,
    #[cfg(feature = "cipher")] MutexGuard<'static, Vec<std::sync::Weak<Pager>>>,
    #[cfg(feature = "cipher")] MutexGuard<'static, Last>,
);

/// The lists held, `LEFT` behind `REGISTRY`, as whoever takes both does, and
/// both behind the last reading of the room. No
/// thread that holds one waits for `db::forked`'s list of the stores open,
/// which is taken before them.
pub(crate) fn hold_registered() -> Registered {
    #[cfg(feature = "cipher")]
    let reading = lock(&READINGS.0);
    Registered(
        lock(&REGISTRY),
        lock(&ONES),
        #[cfg(feature = "cipher")]
        lock(&LEFT),
        #[cfg(feature = "cipher")]
        reading,
    )
}

impl Registered {
    /// In a child just forked: nothing is registered, since every store that
    /// was is its parent's, so one the child opens is found by its own
    /// registration alone. Nothing is freed, which a child may not do as it
    /// is forked: what the lists held is leaked with the stores they are of.
    ///
    /// The caches of closed stores go with them, and emptying their list
    /// gives none of their pages back: the memory files a cache lends from
    /// are shared across the fork, so in the child those pages are its
    /// parent's still, which a handle there reads on through. Left on the
    /// list, a cache the child may not read was counted against the room of
    /// the stores the child opens.
    pub(crate) fn left_to_parent(mut self) {
        // SAFETY: none of what is dropped from the lists is read again.
        unsafe {
            self.0.set_len(0);
            self.1.set_len(0);
            #[cfg(feature = "cipher")]
            self.2.set_len(0);
        }
        #[cfg(feature = "cipher")]
        std::mem::forget((self.3.reading.take(), self.3.begun.take()));
        VAULTS.store(0, Ordering::Release);
    }
}

/// A store kept in one file held open: the registration the door finds its
/// table by (`onefile`), for as long as the store is open.
pub(crate) struct OneHeld(Arc<One>);

impl OneHeld {
    pub(crate) fn one(&self) -> &Arc<One> {
        &self.0
    }
}

impl Drop for OneHeld {
    fn drop(&mut self) {
        let mut reg = door_lock(&ONES, "the door's stores in one file");
        if let Some(i) = reg.iter().position(|o| Arc::ptr_eq(o, &self.0)) {
            reg.swap_remove(i);
            VAULTS.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// `one` registered as the table of the store in its directory, until the
/// answer is dropped.
pub(crate) fn hold_one(one: Arc<One>) -> OneHeld {
    door_lock(&ONES, "the door's stores in one file").push(one.clone());
    VAULTS.fetch_add(1, Ordering::AcqRel);
    OneHeld(one)
}

/// The table of the plain store kept in one file in `dir`, if there is
/// one: what the door routes a plain store's file operations by, and what
/// a plain store's writers ask before they do what only it wants of them
/// (a piece's room said ahead, an index written before its piece's sync).
/// A store under a cipher has none here, whichever way it is kept: its
/// files are its vault's, and its vault's table holds their envelopes
/// (`one_of`).
pub(crate) fn one_under(dir: &Path) -> Option<Arc<One>> {
    if none_held() {
        return None;
    }
    door_lock(&ONES, "the door's stores in one file")
        .iter()
        .find(|o| o.dir == dir)
        .cloned()
}

/// The table of the store kept in one file in `dir`, plain or under a
/// cipher: a plain store's own, or the one a store under a cipher keeps
/// its envelopes in, found by the directory the engine names its files in
/// or by the store's own. For what is the table's whoever's files it
/// holds: the manifest on the device told to it, the segment work's look
/// at what no manifest lists, and a test's reading of its names and
/// places.
pub(crate) fn one_of(dir: &Path) -> Option<Arc<One>> {
    if none_held() {
        return None;
    }
    if let Some(o) = door_lock(&ONES, "the door's stores in one file")
        .iter()
        .find(|o| o.dir == dir)
    {
        return Some(o.clone());
    }
    door_lock(&REGISTRY, "the door's stores under a cipher")
        .iter()
        .find(|v| v.decoy() == dir || v.real() == dir)
        .and_then(|v| v.one().cloned())
}

/// A test's crash of the store under a cipher in `dir` (`Db::crash`): its
/// registration given up, as a dead process's is, so that the store opens
/// again in this process -- a crash returns only once nothing of the store
/// runs, and a registration left behind refused that open as a second one
/// -- and the cache's evictor stopped, since a dead process's cache gives
/// nothing back after it. Left running, every crashed store's evictor read
/// its room every twenty milliseconds for the rest of the process, a
/// `mincore` over every mapped block alive in it, the forgotten stores'
/// among them: at the end of a test binary under `SUPDB_TEST_ONEFILE`
/// fifty-eight of them held the process's map lock between them, and the
/// store a test had open crawled through every `mmap` it made. The
/// forgotten store keeps its vault, its memory files with it, which no
/// open after it finds: what they held and no envelope did is lost, as a
/// dead process's is. Nothing for a store in the clear.
#[cfg(not(feature = "cipher"))]
pub(crate) fn crash(_: &Path) {}
#[cfg(feature = "cipher")]
pub(crate) fn crash(dir: &Path) {
    if let Some(v) = under(dir) {
        v.pager().stop();
        {
            let mut reg = lock(&REGISTRY);
            if let Some(i) = reg.iter().position(|r| same_vault(r, &v)) {
                reg.swap_remove(i);
                VAULTS.fetch_sub(1, Ordering::AcqRel);
            }
        }
        // Its table, where it is kept in one file, killed as a plain
        // store's is (`kill_one`): a merge the forgotten store left
        // running writes nothing into room the store opened after it has
        // given to something else.
        if let Some(one) = v.one() {
            one.kill();
        }
        // And the memory files it held for files with no envelope yet, and
        // those a writer's mapping still holds, closed as a dead process's
        // are: what they held is lost with it, and a mapping made of one
        // reads on. Each is closed through its one description, so every
        // party holding it finds it closed; and outside the table's lock,
        // which a job reading through one may wait for.
        let mut mems: Vec<Arc<Descriptor>> = v
            .files()
            .iter()
            .filter_map(|(_, e)| e.mem.clone())
            .collect();
        mems.extend(lock(v.mapped()).iter().map(|m| m.mem.clone()));
        for m in mems {
            m.close();
        }
    }
}

/// A test's crash of the plain store kept in one file in `dir`
/// (`Db::crash`): its table taken out of the door's reach and killed
/// (`One::kill`), so the store opened in its place is the only one that
/// writes the file. A store under a cipher has its table in its vault,
/// which `crash` takes out of the door's reach.
pub(crate) fn kill_one(dir: &Path) {
    let gone = {
        let mut reg = door_lock(&ONES, "the door's stores in one file");
        reg.iter().position(|o| o.dir == dir).map(|i| {
            VAULTS.fetch_sub(1, Ordering::AcqRel);
            reg.swap_remove(i)
        })
    };
    if let Some(o) = gone {
        o.kill();
    }
}

/// The longest name of the engine's that a directory is given as it is.
/// A partition's name carries its fences in hex, each as long as a key, and a
/// directory holds a name of 255 bytes at most; a guard's suffix and a
/// temp name's ride on it.
const NAME_FITS: usize = 200;

/// The name a directory holds the engine's file `name` under: its own,
/// or, for one longer than `NAME_FITS`, its fields before the fences --
/// the kind, the id and the covered sequence, which the open reads off a
/// listing -- and a hash of the whole in place of the rest. The whole name
/// is the manifest's, which is where a fence lives for every kind of
/// store; a store under a cipher gives the directory no name of the
/// engine's at all, and one kept in one file only those of the files its
/// table does not hold, a run of ordered ingest's segment among them.
pub(crate) fn fitted(name: &str) -> std::borrow::Cow<'_, str> {
    if name.len() <= NAME_FITS {
        return std::borrow::Cow::Borrowed(name);
    }
    long_names();
    std::borrow::Cow::Owned(fitted_slow(name))
}

/// The bit of `VAULTS` that says a name past `NAME_FITS` has been made in
/// this process, or read off a slot: set, and cleared only in a forked
/// child, which holds none of its parent's stores
/// (`Registered::left_to_parent`). With it the door's one load (`behind`)
/// is nonzero for every path, and the slow side gives a file of a
/// directory's own whose name is past what the directory takes its short
/// form (`Behind::Fitted`). A process that has
/// met no such name asks nothing of a path but that load, as before a
/// name could be so long.
const LONG_NAMES: usize = 1 << (usize::BITS - 1);

/// Whether no store under a cipher and none kept in one file is open in
/// the process, whatever `LONG_NAMES` says: what every lookup of such a
/// store asks first, so that a process that has met a long name and holds
/// no such store answers it on the one load, as before it met one.
#[inline(always)]
fn none_held() -> bool {
    VAULTS.load(Ordering::Acquire) & !LONG_NAMES == 0
}

/// A name past `NAME_FITS` may reach the door from here on.
#[cold]
fn long_names() {
    VAULTS.fetch_or(LONG_NAMES, Ordering::AcqRel);
}

/// A fence of `len` bytes is about to be written into a segment's name
/// (`db::fence_hex`): where two of them could take a name past
/// `NAME_FITS`, the door is told before the name reaches it
/// (`long_names`). Told of every such fence, the door is told of every
/// such name; `behind` holds a path it answers on its one load to that.
#[inline]
pub(crate) fn fence_named(len: usize) {
    // A partition's name: its kind, id, sequence and suffix, 35 bytes,
    // and two fences in hex.
    if 35 + 4 * len > NAME_FITS {
        long_names();
    }
}

#[cold]
fn fitted_slow(name: &str) -> String {
    fitted_by(name, name_hash(name))
}

/// FNV-1a over a name's bytes: what a short form carries of the whole.
fn name_hash(name: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in name.as_bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The short form of `name` around the hash `h` of it.
fn fitted_by(name: &str, h: u64) -> String {
    let head = match name.match_indices('-').nth(2) {
        Some((i, _)) if i <= 64 => &name[..i],
        _ => &name[..name.floor_char_boundary(64)],
    };
    let ext = name
        .rfind('.')
        .filter(|&i| name.len() - i <= 8 && !name[i..].contains('-'))
        .map_or("", |i| &name[i..]);
    format!("{head}-={h:016x}{ext}")
}

/// Whether the engine's names `a` and `b`, which differ, are one name in
/// the directory at `dir`: two past what a directory takes whose short
/// forms are the same, in a store of files.
pub(crate) fn one_name(dir: &Path, a: &str, b: &str) -> bool {
    #[cfg(test)]
    if a.len() > NAME_FITS && b.len() > NAME_FITS && lock(&ONE_NAME_IN).as_deref() == Some(dir) {
        return true;
    }
    matches!(stored(dir), Stored::Files) && one_name_by(a, b, name_hash)
}

/// `one_name` for a store of files, by the hash `hash` of a name.
fn one_name_by(a: &str, b: &str, hash: impl Fn(&str) -> u64) -> bool {
    a.len() > NAME_FITS && b.len() > NAME_FITS && fitted_by(a, hash(a)) == fitted_by(b, hash(b))
}

/// A test's: the directory in which every two long names of one segment
/// are taken for one name (`one_name`), as two whose hashes collide are.
#[cfg(test)]
pub(crate) static ONE_NAME_IN: Mutex<Option<PathBuf>> = Mutex::new(None);

/// How the store in a directory is kept, for the one caller that writes
/// what names its files (`db::manifest_image`): as files of the directory,
/// under a cipher, or in one file. One load for a store of files.
pub(crate) enum Stored {
    Files,
    #[cfg(feature = "cipher")]
    Vault(VaultArc),
    One(Arc<One>),
}

/// `Stored` for the store in `dir`.
#[inline]
pub(crate) fn stored(dir: &Path) -> Stored {
    if none_held() {
        return Stored::Files;
    }
    stored_slow(dir)
}

#[cold]
fn stored_slow(dir: &Path) -> Stored {
    if let Some(o) = door_lock(&ONES, "the door's stores in one file")
        .iter()
        .find(|o| o.dir == dir)
    {
        return Stored::One(o.clone());
    }
    match door_lock(&REGISTRY, "the door's stores under a cipher")
        .iter()
        .find(|v| v.decoy() == dir)
    {
        #[cfg(feature = "cipher")]
        Some(v) => Stored::Vault(v.clone()),
        #[cfg(not(feature = "cipher"))]
        Some(v) => match *v {},
        None => Stored::Files,
    }
}

/// What stands behind a path the engine names: nothing, for a file of a
/// directory's own; a store under a cipher; or the table of a store kept
/// in one file, which holds some of its directory's names and not others.
enum Behind {
    Plain,
    #[cfg(feature = "cipher")]
    Vault(VaultArc, String),
    One(Arc<One>, String),
    /// A file of a directory's own whose name is past what a directory
    /// takes (`NAME_FITS`), as the path the directory holds it under
    /// (`fitted`): a file of a store of files, or of a store kept in one
    /// file a file its table does not hold. Each door function goes round
    /// again with that path, which is a plain one.
    Fitted(PathBuf),
}

/// `Behind` for `path`: one load where no such store is open and no name
/// past `NAME_FITS` has been met (`LONG_NAMES`). A path answered on that
/// load is one a directory takes as it is: whoever makes a longer name
/// says so first (`fence_named`, `fitted`), which the assertion holds.
#[inline]
fn behind(path: &Path) -> Behind {
    let v = VAULTS.load(Ordering::Acquire);
    if v == 0 {
        debug_assert!(
            path.file_name().is_none_or(|n| n.len() <= NAME_FITS),
            "a name past what a directory takes reached the door unannounced: {}",
            path.display()
        );
        return Behind::Plain;
    }
    // With no store under a cipher or in one file open, a path whose
    // whole is within what a name may be has a name within it: a plain
    // path on a compare, where a call out of line took the path apart into
    // its directory and its name, in every store of a process that had met
    // a long name once.
    if v == LONG_NAMES && path.as_os_str().len() <= NAME_FITS {
        return Behind::Plain;
    }
    behind_slow(path)
}

/// `behind` for a path a caller of the library names a file by, not the
/// engine: a file of a directory's own goes by that name whatever its
/// length, since the caller looks for it there, and one the system does not
/// take is the system's to refuse.
#[inline]
fn behind_given(path: &Path) -> Behind {
    if none_held() {
        return Behind::Plain;
    }
    match behind_slow(path) {
        Behind::Fitted(_) => Behind::Plain,
        b => b,
    }
}

#[cold]
fn behind_slow(path: &Path) -> Behind {
    let only_long = VAULTS.load(Ordering::Acquire) == LONG_NAMES;
    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return Behind::Plain;
    };
    let fitted = || match name.len() > NAME_FITS {
        true => Behind::Fitted(path.with_file_name(fitted_slow(name))),
        false => Behind::Plain,
    };
    if only_long {
        return fitted();
    }
    if let Some(o) = door_lock(&ONES, "the door's stores in one file")
        .iter()
        .find(|o| o.dir == dir)
    {
        // A file its table holds is the table's, under its whole name;
        // any other is the directory's own.
        if name.len() > NAME_FITS && !o.holds(name) {
            return fitted();
        }
        return Behind::One(o.clone(), name.to_string());
    }
    match door_lock(&REGISTRY, "the door's stores under a cipher")
        .iter()
        .find(|v| v.decoy() == dir)
    {
        #[cfg(feature = "cipher")]
        Some(v) => Behind::Vault(v.clone(), name.to_string()),
        #[cfg(not(feature = "cipher"))]
        Some(v) => match *v {},
        None => fitted(),
    }
}

/// A door function gone round again with the path a directory holds a
/// long-named file under (`Behind::Fitted`): out of the function's line
/// and through a pointer, so that the function is no caller of itself and
/// the compiler lays it out, and into its callers, as it did before it
/// had this arm.
#[cold]
#[inline(never)]
fn round<R>(short: &Path, again: fn(&Path) -> R) -> R {
    again(short)
}

/// `path` as its directory holds it: the short form's path for a file of
/// the directory's own whose name is past what a directory takes
/// (`Behind::Fitted`), and itself otherwise. For the guards, which keep
/// their record by the directory's names.
fn own(path: &Path) -> std::borrow::Cow<'_, Path> {
    if path.file_name().is_none_or(|n| n.len() <= NAME_FITS) {
        return std::borrow::Cow::Borrowed(path);
    }
    match behind_slow(path) {
        Behind::Fitted(p) => std::borrow::Cow::Owned(p),
        _ => std::borrow::Cow::Borrowed(path),
    }
}

/// The store under a cipher whose engine was given `dir`, if `dir` is one.
pub(crate) fn under(dir: &Path) -> Option<VaultArc> {
    if none_held() {
        return None;
    }
    door_lock(&REGISTRY, "the door's stores under a cipher")
        .iter()
        .find(|v| v.decoy() == dir)
        .cloned()
}

/// The store and the name for a path the engine made in its directory.
fn locate(path: &Path) -> Option<(VaultArc, String)> {
    if none_held() {
        return None;
    }
    let vault = under(path.parent()?)?;
    Some((vault, path.file_name()?.to_str()?.to_string()))
}

/// What a level-0 piece costs the process while it stands unmerged
/// (the room's allowance of them, in `db`), in
/// bytes the kernel cannot take back and no top can make room for: two
/// files' inodes and dentries and their mappings in the kernel, and the
/// segment's own structures on the heap. Counted over the full rewrite of
/// thirty million keys under 332 MiB (729dc91, ext4): 21,568 pieces
/// standing beside 81 MB more of the group's kernel memory and 53 MB more
/// of heap in use than the settled store held, 3.75 KB and 2.5 KB a piece.
/// A property of the platform's structures and the engine's, not of a
/// workload: the store's own reading of it cannot resolve six kilobytes a
/// piece under a step of tens of megabytes, so the reading is printed
/// beside this in the census (`room_piece_bytes_n`) and used for nothing.
///
/// And of the store's mode, which decides what a piece is to the kernel
/// (`piece_standing_bytes`): counted the same way a piece, 3,360 of them
/// standing over 56 partitions, the group's kernel memory and the heap in
/// use before and after (`tests/cipher.rs`,
/// `a_pieces_standing_cost_by_mode`, which prints each beside its
/// figure here): 6.1 KB in a directory in the clear, 4.0 KB where the
/// store is one file and a piece an extent of it, 12.3 KB under a cipher,
/// whose pieces are envelopes with their plaintext's units beside them,
/// and 9.1 KB under a cipher in one file.
pub(crate) const PIECE_STANDING_BYTES: u64 = 6 << 10;

/// `PIECE_STANDING_BYTES` by the store's mode: under a cipher, which is
/// a store that holds a vault, or not, in one file or a directory.
pub(crate) fn piece_standing_bytes(held: Option<&Held>, one_file: bool) -> u64 {
    match (held.is_some(), one_file) {
        (false, false) => PIECE_STANDING_BYTES,
        (false, true) => 4 << 10,
        (true, false) => 12 << 10,
        (true, true) => 9 << 10,
    }
}

/// A store under a cipher held open: the registration its engine's file
/// operations find it by, given up at the drop, and the store's use of its
/// cache, whose evictor runs on for as long as a caller's handle reads
/// through it (`Pager::leave`).
pub(crate) struct Held(VaultArc);

impl Held {
    /// What `Vault::open` left to do once the store's lock is taken
    /// (`Vault::owe_under_lock`), for the open to call there.
    #[cfg(feature = "cipher")]
    pub(crate) fn owed_under_lock(
        &self,
        cipher: StoreCipher,
    ) -> impl FnOnce() -> Result<()> + 'static {
        let v = self.0.clone();
        move || v.owe_under_lock(&cipher)
    }

    /// The directory the engine is to name its files in.
    pub(crate) fn dir(&self) -> PathBuf {
        self.0.decoy().clone()
    }

    pub(crate) fn vault(&self) -> &VaultArc {
        &self.0
    }
}

#[cfg(feature = "cipher")]
impl Drop for Held {
    fn drop(&mut self) {
        self.0.pager.leave();
        let mut reg = door_lock(&REGISTRY, "the door's stores under a cipher");
        // A handle reads on through the cache, whose evictor goes on
        // following the room: counted with the open stores' until the last
        // has gone (`followers`).
        if self.0.follows() && self.0.pager.used() {
            lock(&LEFT).push(Arc::downgrade(&self.0.pager));
        }
        if let Some(i) = reg.iter().position(|v| Arc::ptr_eq(v, &self.0)) {
            reg.swap_remove(i);
            VAULTS.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[cfg(feature = "cipher")]
use pager::memfile;

/// Another handle on a memory file with a position of its own, as a second
/// open of a file has: through the process's descriptor table, and where
/// that cannot be read, a duplicate, which shares the position.
#[cfg(feature = "cipher")]
fn reopen(mem: &OsFile, write: bool, append: bool) -> Result<OsFile> {
    use std::os::fd::AsRawFd;
    let path = format!("/proc/self/fd/{}", mem.as_raw_fd());
    let mut o = OpenOptions::new();
    o.read(true);
    if append {
        o.append(true);
    } else if write {
        o.write(true);
    }
    match o.open(path) {
        Ok(f) => Ok(f),
        Err(_) => mem.try_clone(),
    }
}

/// An envelope's file as it is written, each piece handed to the device as
/// soon as it is in the page cache (`sync_file_range`, a hint that waits
/// for nothing): the device writes the pieces behind while the cipher
/// works on the piece ahead, and the sync at the end finds most of the file
/// written. A plain segment's writer does the same for the same reason
/// (`AlignedWriter`); without it an envelope's sync was
/// the whole file's device time after the whole file's cipher time, end to
/// end.
#[cfg(feature = "cipher")]
struct Ahead {
    file: File,
    at: u64,
    hint: bool,
}

#[cfg(feature = "cipher")]
impl Write for Ahead {
    fn write(&mut self, data: &[u8]) -> Result<usize> {
        self.file.write_all_at(data, self.at)?;
        if self.hint {
            self.file.start_writeback(self.at, data.len() as u64);
        }
        self.at += data.len() as u64;
        Ok(data.len())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(feature = "cipher")]
impl Vault {
    /// The table of the store's files, taken by a thread of the normal
    /// scheduling class (`onefile::idle_class_refused`): every open, persist
    /// and read of the store's files waits on it.
    fn files(&self) -> MutexGuard<'_, Table> {
        door_lock(&self.files, "a vault's table of files")
    }

    fn new(
        real: &Path,
        store_key: Key,
        store_id: [u8; 16],
        owed_marker: Option<(Vec<u8>, Vec<u8>)>,
        cipher: &StoreCipher,
    ) -> Result<Vault> {
        let coming = Arc::new(Coming::default());
        Ok(Vault {
            real: real.to_path_buf(),
            decoy: real.join(MARKER),
            store_key,
            store_v2: std::sync::OnceLock::new(),
            owed_marker: Mutex::new(owed_marker),
            store_id,
            bound: AtomicU64::new(u64::MAX),
            places: Mutex::new(Places::default()),
            data: cipher.data.clone(),
            files: Mutex::new(Table::default()),
            persisting: Mutex::new(()),
            mapped: Mutex::new(Vec::new()),
            follows: cipher.cache.is_none() && cipher.room.is_none(),
            pager: {
                let pager = match cipher.cache {
                    Some(bytes) => Pager::new(bytes),
                    None => Pager::following(Box::new(PlatformRoom(
                        cipher.room.clone(),
                        coming.clone(),
                    ))),
                };
                pager.started()?;
                pager.hears(coming.clone());
                pager.merge_beside(cipher.beside);
                pager.drops_keep(cipher.drops_keep);
                pager
            },
            coming,
            one: std::sync::OnceLock::new(),
            counts: Counts::default(),
        })
    }

    /// The table of the store's data file, where the store is kept in one.
    pub(crate) fn one(&self) -> Option<&Arc<One>> {
        self.one.get()
    }

    /// The directory the store's own files are in: the log, the manifest,
    /// the marker, and the data file of a store kept in one.
    pub(crate) fn real_dir(&self) -> &Path {
        &self.real
    }

    /// The store is kept in one file from here: its envelopes are made,
    /// read, renamed and removed as files of `one`, at the names they
    /// would have had in the directory. Said once, where the store is
    /// made or where the slot an open takes says so, before any envelope
    /// is written or read.
    pub(crate) fn keep_in(&self, one: Arc<One>) {
        let _ = self.one.set(one);
    }

    // -- where an envelope is kept ---------------------------------------

    /// An envelope made under `name`, to be written.
    fn env_create(&self, name: &str) -> Result<File> {
        match self.one() {
            Some(one) => one.make(name).and_then(File::ext),
            None => create_plain(&self.real.join(name)).map(File::os),
        }
    }

    /// The envelope under `name` opened to be read as a file.
    fn env_open(&self, name: &str) -> Result<File> {
        match self.one() {
            Some(one) => one
                .reopen(name, false)
                .unwrap_or_else(|| Err(Error::from(ErrorKind::NotFound)))
                .and_then(File::ext),
            None => open_plain(&self.real.join(name)).map(File::os),
        }
    }

    /// The envelope `disk` names as the cache reads it, under `aead`.
    fn env_back(&self, disk: &Disk, aead: SecretAead) -> Result<Back> {
        let name = disk.name();
        match self.one() {
            Some(one) => {
                let (map, room, at) = one
                    .map_held(&name)
                    .unwrap_or_else(|| Err(Error::from(ErrorKind::NotFound)))?;
                Back::over(map, one.data_path(), at, Some(room), aead, &disk.context())
            }
            None => Back::open(&self.real.join(name), aead, &disk.context()),
        }
    }

    /// Whether the store holds an envelope under `name`.
    fn env_exists(&self, name: &str) -> bool {
        match self.one() {
            Some(one) => one.holds(name),
            None => self.real.join(name).exists(),
        }
    }

    /// The envelope under `name` removed, if there is one.
    fn env_remove(&self, name: &str) -> Result<()> {
        if let Some(one) = self.one() {
            one.remove(name);
            return Ok(());
        }
        let path = self.real.join(name);
        #[cfg(all(test, target_os = "linux"))]
        tests::unlink_fails(&path)?;
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// The envelope under `from` renamed `to`, over whatever was there.
    fn env_rename(&self, from: &str, to: &str) -> Result<()> {
        match self.one() {
            Some(one) => one
                .rename(from, to)
                .ok_or_else(|| Error::from(ErrorKind::NotFound)),
            None => {
                let to = self.real.join(to);
                std::fs::rename(self.real.join(from), &to)
                    .map_err(|e| said_at(e, "renaming a file to", &to))
            }
        }
    }

    /// The cache the store's files are read through.
    pub(crate) fn pager(&self) -> &Arc<Pager> {
        &self.pager
    }

    fn register(self) -> Result<Held> {
        let mut reg = door_lock(&REGISTRY, "the door's stores under a cipher");
        if reg.iter().any(|v| v.decoy == self.decoy) {
            return Err(crate::error::marked(
                crate::ErrorKind::Locked,
                Error::new(
                    ErrorKind::AlreadyExists,
                    "the store under a cipher is open in this process already",
                ),
            ));
        }
        let vault = Arc::new(self);
        reg.push(vault.clone());
        VAULTS.fetch_add(1, Ordering::AcqRel);
        Ok(Held(vault))
    }

    /// A store made under `cipher` in `real`, which holds nothing: the
    /// store's key drawn, wrapped and written in the marker, and the marker
    /// durable, before anything else is written.
    pub(crate) fn create(real: &Path, cipher: &StoreCipher) -> Result<Held> {
        // The lock beside nothing else is the lock of a creation that a
        // crash ended, whose leavings `Db::create` swept and whose lock it
        // holds.
        let others = std::fs::read_dir(real)
            .map_err(|e| said_at(e, "listing", real))?
            .flatten()
            .any(|e| e.file_name() != "LOCK");
        if others {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                "a store under a cipher is made in an empty directory, and this one is not",
            ));
        }
        if cipher.expect.is_some() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "a store is made with a mark of a store given (StoreCipher::expect): a new store \
                 is no store a mark was taken of",
            ));
        }
        // Before the marker: a platform with no memory files makes no store.
        drop(memfile()?);
        let key = Key::draw()?;
        let mut store_id = [0u8; 16];
        drawn(&mut store_id)?;
        // The caller's wrap first: a cipher that cannot answer makes no
        // store, and the directory is left empty.
        let bytes = marker_bytes(cipher, &store_id, 0, &key, "could not wrap the store's key")?;
        let v = Vault::new(real, key, store_id, None, cipher)?;
        write_marker(real, &bytes)?;
        v.register()
    }

    /// The store in `real` opened under `cipher`: the marker read, and the
    /// store's key unwrapped, which is where a wrong key is refused. A
    /// marker of v0.1.0's layout is wrapped again as of this one's here,
    /// where the caller's cipher can refuse it before anything is written,
    /// and written once the open has decided (`finish_open`).
    pub(crate) fn open(real: &Path, cipher: &StoreCipher) -> Result<Held> {
        // A platform with no memory files opens no store, as it makes none.
        drop(memfile()?);
        let bytes = match read_plain(&real.join(MARKER)) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // A directory with nothing of a store in it -- nothing, or a
                // lock alone -- is no store, not one kept in the clear.
                let bare = std::fs::read_dir(real)
                    .map_err(|e| said_at(e, "listing", real))?
                    .flatten()
                    .all(|e| e.file_name() == "LOCK");
                if bare {
                    return Err(crate::error::marked(
                        crate::ErrorKind::NoStore,
                        Error::new(
                            ErrorKind::NotFound,
                            format!(
                                "no store at {}: the directory holds nothing of one; a store is \
                                 made there by a creation",
                                real.display()
                            ),
                        ),
                    ));
                }
                if let Some(name) = sealed_name(real)? {
                    return Err(Error::new(
                        ErrorKind::InvalidData,
                        format!(
                            "refused: {name} is sealed under a cipher, and the store's marker, \
                             {MARKER}, which holds its key, wrapped, is not in the directory: put \
                             the marker back from a copy; nothing was removed"
                        ),
                    ));
                }
                return Err(Error::new(
                    ErrorKind::PermissionDenied,
                    "a cipher was given to a store that is not kept under one: it would go on in \
                     the clear",
                ));
            }
            Err(e) => return Err(e),
        };
        let m = marker_read(&bytes)?;
        // Another store under the same key, put in this one's place whole,
        // is refused by its id before the caller's key is asked of it.
        if let Some(&mark) = cipher.expect.as_deref() {
            if mark.store != m.store_id {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    format!(
                        "refused: the directory holds the store {}, and the mark the caller \
                         holds is of the store {}: another store; nothing was removed",
                        hex16(&m.store_id),
                        hex16(&mark.store)
                    ),
                ));
            }
        }
        let key = marker_unwrap(&m, cipher.master()?)?;
        // Owed with the marker it is to replace, as read: what is written
        // is decided on the marker as it stands then (`finish_open`).
        let owed = if m.version == MARKER_V2 {
            let anew = marker_bytes(
                cipher,
                &m.store_id,
                first_bound(real)?,
                &key,
                "could not wrap the store's key to write its marker anew",
            )?;
            Some((bytes, anew))
        } else {
            None
        };
        let v = Vault::new(real, key, m.store_id, owed, cipher)?;
        if m.version != MARKER_V2 {
            v.bound.store(m.bound, Ordering::Relaxed);
        }
        v.register()
    }

    /// The marker owed made again under the store's `LOCK`, where a log file
    /// was begun since `open` made it: until the lock is held a v0.1.0 that
    /// has the store open may rotate its log, and a marker naming that file
    /// as the first of this layout would refuse the store's own log. No
    /// other process begins one from here.
    pub(crate) fn owe_under_lock(&self, cipher: &StoreCipher) -> Result<()> {
        let mut owed = lock(&self.owed_marker);
        let Some((_, anew)) = owed.as_mut() else {
            return Ok(());
        };
        let bound = first_bound(&self.real)?;
        if marker_read(anew)?.bound != bound {
            *anew = marker_bytes(
                cipher,
                &self.store_id,
                bound,
                &self.store_key,
                "could not wrap the store's key to write its marker anew",
            )?;
        }
        Ok(())
    }

    /// The marker of this layout owed a store of v0.1.0's written, once the
    /// open has decided the store is what it reads and before it writes
    /// a log file or a segment of this layout's (`Db::open`). From then on a build of
    /// v0.1.0 refuses the store by the marker's version.
    ///
    /// Written only over the marker the open read, under the exclusion the
    /// marker's writers share (`marker_excl`). A store handed to another of
    /// the caller's keys since that read (`rewrap`, which runs beside an
    /// open store) has a marker of this layout already, under that key,
    /// and nothing is owed it: written over, the rewrap that had answered
    /// was undone, and a caller that retired the old key on its answer
    /// held a store no key of theirs opened. The store takes the first
    /// log file of this layout that marker names.
    pub(crate) fn finish_open(&self) -> Result<()> {
        let mut owed = lock(&self.owed_marker);
        let Some((read, anew)) = owed.as_ref() else {
            return Ok(());
        };
        let _excl = marker_excl(&self.real)?;
        let stands = read_plain(&self.decoy)?;
        let bound = if stands == *read {
            replace_marker(&self.real, anew)?;
            u64::from_le_bytes(anew[40..48].try_into().unwrap())
        } else {
            let m = marker_read(&stands)?;
            if m.store_id != self.store_id || m.version == MARKER_V2 {
                return Err(refused(
                    "the store's marker was changed while the store was opened, and not by a \
                     hand over to another key; nothing was removed",
                ));
            }
            m.bound
        };
        self.bound.store(bound, Ordering::Relaxed);
        *owed = None;
        Ok(())
    }

    /// The store's id, as its marker names it.
    pub(crate) fn store_id(&self) -> [u8; 16] {
        self.store_id
    }

    /// The first log file of this layout: one of v0.1.0's form at or past
    /// it is not the store's. Every id where the marker is still v0.1.0's.
    pub(crate) fn log_bound(&self) -> u64 {
        self.bound.load(Ordering::Relaxed)
    }

    /// A test's: the marker v0.1.0 made of a store of this id and key.
    #[cfg(all(test, feature = "cipher", target_os = "linux"))]
    pub(crate) fn old_marker(&self, cipher: &StoreCipher) -> Vec<u8> {
        let mut m = marker_head(cipher.key_id, &self.store_id, 0)[..MARKER_HEAD_V2].to_vec();
        m[8..12].copy_from_slice(&MARKER_V2.to_le_bytes());
        let wrap = cipher.master().unwrap().wrap(&self.store_key.0[..], &m);
        m.extend_from_slice(&wrap.unwrap());
        assert_eq!(m.len(), MARKER_LEN_V2);
        m
    }

    /// A test's: the marker's bound as v0.1.0's marker leaves it.
    #[cfg(all(test, feature = "cipher", target_os = "linux"))]
    pub(crate) fn unbounded(&self) {
        self.bound.store(u64::MAX, Ordering::Relaxed);
    }

    /// A record an open's walk of a sealed log took past one that failed
    /// its check, counted (`CipherCounts::looked_past`).
    pub(crate) fn looked_past(&self) {
        Counts::add(&self.counts.looked_past, 1);
    }

    /// The entries of the table looked at so far (`Table::looked`).
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn looked(&self) -> u64 {
        self.files().looked.get()
    }

    /// What the store has done with its cipher, and what it holds.
    pub(crate) fn counts(&self) -> CipherCounts {
        let files = self.files().iter().filter(|(_, e)| e.mem.is_some()).count();
        self.counts.read(files as u64, self.pager.counts())
    }

    /// The cipher a wrap or a slot under the store's key drawing `salt` is
    /// sealed under: a key derived from the store's and the salt by HKDF,
    /// made where it stays, and the stack the derivation ran on zeroed.
    fn sealer(&self, salt: &[u8; SALT]) -> Result<SecretAead> {
        let mut k = Key::zeroed()?;
        crypt::hkdf_sha256(
            salt,
            self.store_key.bytes(),
            b"supdb store seal",
            &mut k.0[..],
        );
        pager::secret::scrub_stack();
        (self.data)(k.bytes())
    }

    /// The cipher under the store's key itself, which v0.1.0 sealed its
    /// wraps and slots under.
    fn store_v2(&self) -> Result<&DynAead> {
        if let Some(c) = self.store_v2.get() {
            return Ok(&**c);
        }
        let c = (self.data)(self.store_key.bytes())?;
        Ok(&**self.store_v2.get_or_init(|| c))
    }

    /// `plain` sealed under the store's key: `salt | nonce | ciphertext |
    /// tag`, under a key of the seal's own, salt and nonce drawn for it.
    fn seal_store(&self, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
        let mut salt = [0u8; SALT];
        drawn(&mut salt)?;
        let mut nonce = [0u8; NONCE];
        drawn(&mut nonce)?;
        let aead = self.sealer(&salt)?;
        let mut out = Vec::with_capacity(SALT + NONCE + plain.len() + TAG);
        out.extend_from_slice(&salt);
        out.extend_from_slice(&seal(&*aead, nonce, aad, plain)?);
        Ok(out)
    }

    /// What `seal_store` sealed, or nothing where its tag does not hold.
    fn unseal_store(&self, aad: &[u8], sealed: &[u8]) -> Result<Option<crypt::Wiped>> {
        let Some(salt) = sealed.get(..SALT) else {
            return Ok(None);
        };
        let aead = self.sealer(salt.try_into().unwrap())?;
        unseal(&*aead, aad, &sealed[SALT..])
    }

    /// A key wrapped under the store's, bound to what it is the key of.
    fn wrap(&self, of: &[u8], key: &Key) -> Result<Wrapped> {
        let w = self.seal_store(of, &key.0[..])?;
        Ok(Wrapped::read(&w).expect("a wrap is a wrap's length"))
    }

    /// A key wrapped as v0.1.0 wrapped one, under the store's key itself,
    /// for a log file of that release's form given its header again; its
    /// nonce drawn whole for it.
    fn wrap_v2(&self, of: &[u8], key: &Key) -> Result<Wrapped> {
        let mut nonce = [0u8; NONCE];
        drawn(&mut nonce)?;
        let w = seal(self.store_v2()?, nonce, of, &key.0[..])?;
        Ok(Wrapped::read(&w).expect("a wrap is a wrap's length"))
    }

    /// The key `wrapped` holds, of either form, where it is the store's
    /// wrap of a key bound to `of`; nothing where it is not.
    fn unwrap(&self, of: &[u8], wrapped: &[u8]) -> Result<Option<Key>> {
        match wrapped.len() {
            WRAPPED => {
                let salt: &[u8; SALT] = wrapped[..SALT].try_into().unwrap();
                let aead = self.sealer(salt)?;
                unseal_key(&*aead, of, &wrapped[SALT..])
            }
            WRAPPED_V2 => unseal_key(self.store_v2()?, of, wrapped),
            _ => Ok(None),
        }
    }

    fn file_aad(token: &Token) -> [u8; 20] {
        let mut a = [0u8; 20];
        a[..4].copy_from_slice(b"file");
        a[4..].copy_from_slice(token);
        a
    }

    // -- the door's kept side ------------------------------------------

    fn make(&self, name: &str) -> Result<OsFile> {
        let mem = memfile()?;
        let handle = mem.try_clone()?;
        // Over a name that exists, as a create truncates: the entry before
        // is forgotten, and an envelope it had is the sweep's at the next
        // open unless a persist writes over it first.
        self.files().insert(
            name.to_string(),
            Entry {
                mem: Some(Arc::new(Descriptor::new(mem))),
                page: None,
                disk: None,
            },
        );
        Ok(handle)
    }

    /// `name`, a file just made, is to hold `bytes` (`Coming`).
    fn expect(&self, name: &str, bytes: u64) {
        let mem = self.files().get(name).and_then(|e| e.mem.clone());
        if let Some(mem) = mem {
            self.coming.expect(&mem, bytes);
            Counts::add(&self.counts.expected, bytes);
        }
    }

    /// The envelope `disk` names, opened under its file's key.
    fn back_of(&self, disk: &Disk) -> Result<Back> {
        let key = self
            .unwrap(&Vault::file_aad(&disk.token), disk.wrapped.bytes())?
            .ok_or_else(|| refused("a file's key does not unwrap under the store's"))?;
        Ok(self
            .env_back(disk, (self.data)(key.bytes())?)?
            .remade(disk.kind == Kind::Form)
            .named(disk.name()))
    }

    /// A view of the file beside the cache, read in order under `hold`
    /// (`pager::Stream`), where the file has its envelope and the hold is to
    /// read it so (`pager::Hold::beside`); `None` where it is read through
    /// the cache.
    fn stream_of(&self, name: &str, hold: &pager::Hold) -> Result<Option<Arc<pager::Stream>>> {
        let (disk, cached) = {
            let files = self.files();
            let e = files
                .get(name)
                .ok_or_else(|| Error::from(ErrorKind::NotFound))?;
            match (&e.disk, &e.mem, &e.page) {
                // In its writer's memory file still, or with no envelope:
                // the cache holds it whole, or will once it is viewed.
                (None, _, _) | (Some(_), Some(_), None) => return Ok(None),
                (Some(d), _, page) => (d.clone(), page.clone()),
            }
        };
        let len = match &cached {
            Some(p) => p.len_of(),
            None => self.back_of(&disk)?.plain_len(),
        };
        if !hold.beside(len) {
            return Ok(None);
        }
        Ok(Some(hold.stream(
            self.back_of(&disk)?,
            cached,
            &label(name, Some(&disk)),
        )?))
    }

    /// The file as it is read: the cache's view of it, made here if it has
    /// none yet. A file still in its writer's memory file is taken whole,
    /// every chunk present, and is the cache's to give back once it has
    /// its envelope; a file known by its envelope alone starts with
    /// nothing present. Every name over the file takes the one view.
    fn page_of(&self, name: &str) -> Result<Arc<Paged>> {
        let mut files = self.files();
        let e = files
            .get(name)
            .cloned()
            .ok_or_else(|| Error::from(ErrorKind::NotFound))?;
        if let Some(p) = e.page {
            return Ok(p);
        }
        let page = match (&e.mem, &e.disk) {
            (Some(mem), disk) => {
                let len = mem.metadata()?.len();
                let p =
                    mem.with(|f| Paged::adopt(&self.pager, f, len, &label(name, disk.as_ref())))?;
                if let Some(d) = disk {
                    p.back(self.back_of(d)?)?;
                }
                p
            }
            (None, Some(d)) => Paged::sparse(&self.pager, self.back_of(d)?, &label(name, Some(d)))?,
            (None, None) => return Err(Error::from(ErrorKind::NotFound)),
        };
        let backed = page.backed();
        match (&e.mem, &e.disk) {
            (Some(mem), _) => files.each(|o| {
                if o.over_mem(mem) && o.page.is_none() {
                    o.page = Some(page.clone());
                    if backed {
                        // The memory file's descriptor: the view's mapping
                        // keeps the file, and nothing else reads it.
                        o.mem = None;
                    }
                }
            }),
            (None, Some(d)) => files.view(d, &page),
            (None, None) => {}
        }
        Ok(page)
    }

    /// The views of `name`'s envelope let go, under every name over it: another
    /// file stands in its place, and the next view is of that one. A view
    /// kept would read the file that was for as long as the store is open,
    /// and what the new one holds would be found at the next open.
    fn view_anew(&self, name: &str) {
        let mut files = self.files();
        let Some(d) = files.get(name).and_then(|e| e.disk.clone()) else {
            return;
        };
        let gone = files.views_let_go(&d);
        // Freed with the lock given back.
        drop(files);
        drop(gone);
    }

    fn len(&self, name: &str) -> Result<u64> {
        let disk = {
            let files = self.files();
            let e = files
                .get(name)
                .ok_or_else(|| Error::from(ErrorKind::NotFound))?;
            if let Some(mem) = &e.mem {
                return Ok(mem.metadata()?.len());
            }
            if let Some(page) = &e.page {
                return Ok(page.size());
            }
            e.disk
                .clone()
                .ok_or_else(|| Error::from(ErrorKind::NotFound))?
        };
        // From the envelope's header, which says how much plaintext it
        // holds: a length asked of a file nothing has read yet. No tag has
        // been read, so the header is held to the envelope's own length
        // first, as the open of one holds it (`crypt::checked_header`): a
        // length answered here describes bytes that are there. Every
        // chunk's tag covers it, and the first read refuses one changed.
        let mut head = [0u8; crypt::Header::LEN];
        let env = self.env_open(&disk.name())?;
        env.read_exact_at(&mut head, 0)?;
        let hdr = crypt::of_a_store(crypt::Header::parse(&head).map_err(Error::from))?;
        if env.len()? != hdr.stored_len() {
            return Err(refused(&format!(
                "{}: an envelope whose header describes another length than it has",
                label(name, Some(&disk))
            )));
        }
        // And to the shape the store writes, as the cache's open of it
        // holds it (`pager::Back::over`).
        if hdr.chunk_shift() != pager::CHUNK_SHIFT {
            return Err(refused(&format!(
                "{}: an envelope of another shape than a store's files are written in",
                label(name, Some(&disk))
            )));
        }
        Ok(hdr.plain_len())
    }

    /// The file under `name` removed. An envelope that cannot be unlinked
    /// leaves the name as it was, for a caller to ask again
    /// (`db::Maint::unlink_retired`): the name gone first, nothing of this
    /// open knew of the envelope left.
    fn remove(&self, name: &str) -> Result<()> {
        let mut files = self.files();
        let disk = files
            .get(name)
            .ok_or_else(|| Error::from(ErrorKind::NotFound))?
            .disk
            .clone();
        if let Some(d) = disk {
            let held = |x: &Disk| files.over(x).iter().any(|n| n != name);
            // The envelope goes with the last name over it.
            if !held(&d) {
                if d.kind == Kind::Seg {
                    // The form file beside a segment goes with it where no
                    // name of the store's holds it: one written and never
                    // attached by this open of the store (`companion`).
                    let z = Disk {
                        kind: Kind::Form,
                        ..d.clone()
                    };
                    if !held(&z) {
                        self.env_remove(&z.name())?;
                    }
                }
                self.env_remove(&d.name())?;
            }
        }
        files.remove(name);
        Ok(())
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        let mut files = self.files();
        let e = files
            .remove(from)
            .ok_or_else(|| Error::from(ErrorKind::NotFound))?;
        files.insert(to.to_string(), e);
        Ok(())
    }

    fn link(&self, from: &str, to: &str) -> Result<()> {
        let mut files = self.files();
        if files.contains_key(to) {
            return Err(Error::from(ErrorKind::AlreadyExists));
        }
        let e = files
            .get(from)
            .cloned()
            .ok_or_else(|| Error::from(ErrorKind::NotFound))?;
        files.insert(to.to_string(), e);
        Ok(())
    }

    /// A file being written, opened to be mapped by its writer
    /// (`open_mapped`), and the memory file the mapping is counted
    /// against. One that has its envelope is refused, as `reopen_written`
    /// refuses it: it is read through the cache's view.
    fn map_written(&self, name: &str) -> Result<(OsFile, Arc<Descriptor>)> {
        let files = self.files();
        let mem = files
            .get(name)
            .ok_or_else(|| Error::from(ErrorKind::NotFound))?
            .mem
            .clone()
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::Unsupported,
                    "a file of a store under a cipher that has its envelope is read through \
                     its mapping",
                )
            })?;
        let file = mem.with(|f| reopen(f, false, false))?;
        let mut mapped = lock(&self.mapped);
        match mapped.iter_mut().find(|m| Arc::ptr_eq(&m.mem, &mem)) {
            Some(m) => m.maps += 1,
            None => mapped.push(MappedFile {
                mem: mem.clone(),
                maps: 1,
                owed: None,
            }),
        }
        Ok((file, mem))
    }

    /// A mapping of `mem` has gone (`Mapped`): with the last of them, the
    /// view that waited for its envelope gets it, and the file is the
    /// cache's to give back. A view that cannot be given its envelope
    /// stays whole in memory, which is what it was.
    fn unmapped(&self, mem: &Arc<Descriptor>) {
        let _files = self.files();
        let mut mapped = lock(&self.mapped);
        let Some(i) = mapped.iter().position(|m| Arc::ptr_eq(&m.mem, mem)) else {
            return;
        };
        mapped[i].maps -= 1;
        if mapped[i].maps > 0 {
            return;
        }
        if let Some((page, disk)) = mapped.swap_remove(i).owed {
            if let Ok(back) = self.back_of(&disk) {
                let _ = page.back(back);
            }
        }
    }

    /// A kept file opened to be written again. One that has an envelope is
    /// refused: the envelope would no longer be the file, and nothing
    /// would say so.
    fn rewrite(&self, name: &str, append: bool) -> Result<OsFile> {
        let mem = {
            let files = self.files();
            let e = files
                .get(name)
                .ok_or_else(|| Error::from(ErrorKind::NotFound))?;
            if e.disk.is_some() || e.page.is_some() {
                return Err(Error::new(
                    ErrorKind::PermissionDenied,
                    "a file of a store under a cipher is written once: it has its envelope, or \
                     a reader",
                ));
            }
            e.mem
                .clone()
                .ok_or_else(|| Error::from(ErrorKind::NotFound))?
        };
        mem.with(|f| reopen(f, true, append))
    }

    /// A kept file opened to be read as a file: one still in its writer's
    /// memory file. A file with its envelope is read through its mapping
    /// (`map`) and has no descriptor to hand out.
    fn reopen_written(&self, name: &str) -> Result<OsFile> {
        let mem = self
            .files()
            .get(name)
            .ok_or_else(|| Error::from(ErrorKind::NotFound))?
            .mem
            .clone()
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::Unsupported,
                    "a file of a store under a cipher that has its envelope is read through \
                     its mapping",
                )
            })?;
        mem.with(|f| reopen(f, false, false))
    }

    /// The kept names, and the names in the directory the engine seals
    /// itself.
    fn names(&self) -> Result<Vec<String>> {
        let mut out: Vec<String> = self.files().names.keys().cloned().collect();
        for entry in std::fs::read_dir(&self.real).map_err(|e| said_at(e, "listing", &self.real))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if passes(&name) {
                out.push(name);
            }
        }
        Ok(out)
    }

    // -- envelopes -----------------------------------------------------

    /// `mem`'s bytes written to the directory as an envelope under `key`,
    /// and synced where `sync` says so.
    ///
    /// Through the page cache, each piece handed to the device behind the
    /// cipher (`Ahead`), and left there: the kernel's cache of the
    /// ciphertext is what a chunk is decrypted from when the store's own
    /// cache has given it back, and it is the kernel's to reclaim. The
    /// first version dropped it once it was synced, where the store's
    /// cache had taken the plaintext whole, and a store larger than its
    /// cache read every chunk it had given back from the device. Written
    /// past the cache instead (`O_DIRECT`, a megabyte at a time), the same
    /// envelope took half as long again: each piece waits for the device
    /// where the cached pieces go to it together.
    fn write_envelope(&self, mem: &OsFile, disk: &Disk, key: &Key, sync: bool) -> Result<u64> {
        self.write_envelope_at(mem, &disk.name(), disk, key, sync)
    }

    /// `write_envelope` under a name of the caller's choosing, the envelope
    /// still `disk`'s, bound to its kind and token. One that fails leaves
    /// no file: the store knows a file by its envelope's name only once it
    /// is written, and nothing would remove a part of one. One that is not synced
    /// here rides the next sync of the store's data file where the store is
    /// kept in one (`File::ride`), which is nothing for a file of the
    /// directory's.
    fn write_envelope_at(
        &self,
        mem: &OsFile,
        name: &str,
        disk: &Disk,
        key: &Key,
        sync: bool,
    ) -> Result<u64> {
        // Nothing is made durable in a store whose read met a changed
        // byte: the seal that would write this answers the failure.
        self.pager.check()?;
        let aead = (self.data)(key.bytes())?;
        let len = mem.metadata()?.len();
        // Under a key of the file's own, which has no name of the caller's.
        let opts = EncryptOptions::default();
        let file = self.env_create(name)?;
        self.envelope_into(file, mem, len, name, disk, &*aead, &opts, sync)
            .inspect_err(|_| drop(self.env_remove(name)))
    }

    /// The envelope of the `len` bytes of `mem` written into `file`, made
    /// under `name` for it (`write_envelope_at`).
    #[allow(clippy::too_many_arguments)] // one call's, split for its error
    fn envelope_into(
        &self,
        file: File,
        mem: &OsFile,
        len: u64,
        name: &str,
        disk: &Disk,
        aead: &dyn crypt::Aead,
        opts: &EncryptOptions,
        sync: bool,
    ) -> Result<u64> {
        // In the store's data file the envelope's room is said before its
        // first byte: its length is its plaintext's and its chunks' tags,
        // known here. A file written there with no word of its size is
        // given its first write's room, and each time it outgrows what
        // stands free behind it -- which beside three merges and the
        // builds is most times -- it is moved, its bytes copied
        // (`onefile::ExtFile::placed`): a load of ten million keys sent
        // the device a third to a half more bytes than a store of files'
        // and its merges were still writing a gigabyte and a half inside
        // the scan pass after a full rewrite, a third of that pass's rate.
        if let Some(one) = self.one() {
            if let Ok(h) = crypt::Header::new(len, opts.chunk_shift, [0; 16], opts.key_id) {
                one.expect(name, h.stored_len());
            }
        }
        let mut out = Ahead {
            file,
            at: 0,
            hint: sync,
        };
        let ctx = disk.context();
        if len == 0 {
            crypt::encrypt_for(&crate::bytes::SliceBytes(&[]), &mut out, aead, opts, &ctx)?;
        } else {
            // SAFETY: a mapping of a memory file the store owns, whose
            // writer has finished with it.
            let map = unsafe { memmap2::Mmap::map(mem)? };
            keep_out_of_core(map.as_ptr(), map.len());
            let src = MmapBytes::from_map(map);
            crypt::encrypt_for(&src, &mut out, aead, opts, &ctx)?;
        }
        #[cfg(all(test, target_os = "linux"))]
        tests::envelope_hook(self, name)?;
        let out = out.file;
        if sync {
            out.sync_all().map_err(sync_failed)?;
        } else {
            out.ride();
        }
        Counts::add(&self.counts.persisted, 1);
        Counts::add(&self.counts.persisted_bytes, len);
        Ok(len)
    }

    /// Whether the cache holds, or will take, the plaintext of the file in
    /// `mem` whole once it has its envelope: a view a reader has made of it
    /// already is one it keeps, and a file nobody has read yet is taken
    /// where the cache has room for it under its budget. A store that fits
    /// its cache therefore reads what it wrote without decrypting it, and
    /// one that does not leaves a merge's output to be read from its
    /// envelope, by the chunk, when something wants it.
    fn keeps(&self, mem: &Arc<Descriptor>) -> bool {
        let viewed = self
            .files()
            .iter()
            .any(|(_, e)| e.page.is_some() && e.over_mem(mem));
        viewed || mem.metadata().is_ok_and(|m| self.pager.room_for(m.len()))
    }

    /// The file in `mem` has its envelope `disk`: from here it is the
    /// cache's. A view of it gets the envelope behind it, so its chunks
    /// may be given back; with `keep` and no view yet, one is made of the
    /// memory file whole; and either way every name over the file gives up
    /// the memory file's descriptor, which only the view's mapping needs.
    ///
    /// `files` is the table, locked by the caller since before it named
    /// the envelope in it, and that is the point: a memory file has one
    /// view. The first version took the lock again here, and a reader
    /// that mapped the file between the naming and this made its view
    /// from the memory file and the envelope both and took the memory
    /// file from every entry, so this found no entry over the memory file,
    /// made a second view of it for nobody, and the evictor, giving back a
    /// megabyte of that view in the instant before it was dropped, punched
    /// the memory file under the first: a segment's hash slots read as
    /// zeroes, its key as absent, and a delete in it was not seen. One
    /// seed in two hundred of the fuzz under a cache of sixteen kilobytes.
    fn settled(
        &self,
        files: &mut Table,
        name: &str,
        mem: &Arc<Descriptor>,
        disk: &Disk,
        keep: bool,
    ) -> Result<()> {
        let viewed = files
            .iter()
            .filter(|(_, e)| e.over_mem(mem))
            .find_map(|(_, e)| e.page.clone());
        // A file its writer still maps is not the cache's to give back
        // yet: its view, the one a reader made or the one made here,
        // waits for its envelope until the mapping has gone (`unmapped`).
        // Whole in memory meanwhile, as it was while it was written, and
        // read with nothing decrypted.
        let mut mapped = lock(&self.mapped);
        let mut held = mapped.iter_mut().find(|m| Arc::ptr_eq(&m.mem, mem));
        let mut give = |p: &Arc<Paged>| -> Result<()> {
            match held.as_mut() {
                Some(m) => m.owed = Some((p.clone(), disk.clone())),
                None => p.back(self.back_of(disk)?)?,
            }
            Ok(())
        };
        let page = match viewed {
            Some(p) => {
                give(&p)?;
                Some(p)
            }
            None if keep => {
                let len = mem.metadata()?.len();
                let p =
                    mem.with(|f| Paged::adopt(&self.pager, f, len, &label(name, Some(disk))))?;
                give(&p)?;
                Counts::add(&self.counts.adopted, 1);
                Some(p)
            }
            None => {
                Counts::add(&self.counts.left, 1);
                None
            }
        };
        files.each(|e| {
            if e.over_mem(mem) {
                e.page = page.clone();
                e.mem = None;
            }
        });
        Ok(())
    }

    /// Every segment in `pairs` durable in the directory as an envelope,
    /// each with its ordered index beside it where the store holds one, and
    /// the token and wrapped key of each segment, in order: what a manifest
    /// that names them is written after and carries.
    ///
    /// Both are synced, as a plain store syncs them (`db::sync_landing`):
    /// the cache reads either back from its envelope, and a chunk of one the
    /// device refused fails its tag, which the store then answers for the
    /// rest of its life.
    ///
    /// `named` is a manifest's call, for which a name the store does not
    /// hold is an error: the manifest would name nothing. Without it the
    /// call is the one a seal or a merge makes where a plain store fsyncs,
    /// ahead of any manifest, and a name gone by then -- a piece a
    /// promotion has linked under another name and unlinked -- is passed
    /// over, since whichever manifest names the file writes it.
    ///
    /// `dir_sync` is the directory's own fsync after an envelope was
    /// made: off for a merge's piece written as it is finished
    /// (`persist_one`), whose merge syncs the directory once at its end
    /// (`merge_dir_sync`).
    pub(crate) fn persist(
        &self,
        pairs: &[(String, Option<String>)],
        named: bool,
    ) -> Result<Vec<FileKey>> {
        self.persist_with(pairs, named, true)
    }

    fn persist_with(
        &self,
        pairs: &[(String, Option<String>)],
        named: bool,
        dir_sync: bool,
    ) -> Result<Vec<FileKey>> {
        super::pager::holds_nothing("waits for another's envelope");
        let _one = lock(&self.persisting);
        // The directory held before the first envelope is made, for the
        // fsync that names them: one opened at the fsync answers `Ok` over
        // a failure another description reported first (`HeldDir`).
        let mut held = if self.one().is_none() && dir_sync {
            Some(hold_dir(&self.real)?)
        } else {
            None
        };
        let mut out = Vec::with_capacity(pairs.len());
        let mut made = false;
        for (seg, ord) in pairs {
            let Some(entry) = self.files().get(seg).cloned() else {
                if named {
                    // The store's own record names it: damage, whatever an
                    // open that skips a missing file reads of its kind.
                    return Err(crate::error::marked(
                        crate::ErrorKind::Damaged,
                        Error::new(
                            ErrorKind::NotFound,
                            format!(
                                "a manifest names a file the store does not hold ({})",
                                label(seg, None)
                            ),
                        ),
                    ));
                }
                continue;
            };
            let disk = match entry.disk {
                Some(d) => d,
                None => {
                    let mem = entry.mem.ok_or_else(|| Error::from(ErrorKind::NotFound))?;
                    let key = Key::draw()?;
                    let mut token = [0u8; 16];
                    drawn(&mut token)?;
                    let disk = Disk {
                        token,
                        wrapped: self.wrap(&Vault::file_aad(&token), &key)?,
                        kind: Kind::Seg,
                    };
                    // In the store's data file the segment's ordered index
                    // is written ahead of it, with no sync of its own, and
                    // the segment's sync covers both: it is a sync of the
                    // data file, made through the segment's own handle,
                    // which answers its writes' errors as no other
                    // handle's sync does once one has reported them. One
                    // flush of the device a segment, where a sync of the
                    // segment and then one for its index were two; and
                    // the manifest this call is for lists the index, since
                    // a manifest lists what a sync has covered and an
                    // index it does not list is room the next open gives
                    // away. A plain store kept in one file writes its
                    // index ahead of its piece's sync for the same reason
                    // (`Emitter::leave_piece`).
                    let ahead = match (self.one(), ord) {
                        (Some(_), Some(ord)) => self.ord_envelope(ord, &disk, &key)?,
                        _ => None,
                    };
                    let keep = self.keeps(&mem);
                    #[cfg(all(test, target_os = "linux"))]
                    tests::persist_gate(&self.real);
                    // The index's envelope goes with a segment's that
                    // fails: it is under a token no segment has.
                    mem.with(|f| self.write_envelope(f, &disk, &key, true))
                        .inspect_err(|_| {
                            if let Some((_, odisk, _)) = &ahead {
                                let _ = self.env_remove(&odisk.tmp_name());
                            }
                        })?;
                    made = true;
                    if named {
                        Counts::add(&self.counts.late, 1);
                    }
                    let mut files = self.files();
                    // Every name over the same memory file: a link made
                    // before the envelope was.
                    let over: Vec<String> = files
                        .iter()
                        .filter(|(_, e)| e.disk.is_none() && e.over_mem(&mem))
                        .map(|(n, _)| n.clone())
                        .collect();
                    for n in &over {
                        files.kept(n, &mem, &disk);
                    }
                    let held = !over.is_empty();
                    if held {
                        // Under the one lock with the naming above.
                        self.settled(&mut files, seg, &mem, &disk, keep)?;
                    } else {
                        // Removed while its envelope was written: nobody's.
                        let _ = self.env_remove(&disk.name());
                    }
                    drop(files);
                    if let (Some(ord), Some((omem, odisk, okeep))) = (ord, ahead) {
                        self.ord_settled(ord, &omem, &odisk, okeep)?;
                    }
                    disk
                }
            };
            // The index of a store of files, written behind its segment;
            // and in either store one composed after its segment had its
            // envelope, which an open that found none makes.
            if let Some(ord) = ord {
                let waits = matches!(
                    self.files().get(ord),
                    Some(Entry {
                        mem: Some(_),
                        disk: None,
                        ..
                    })
                );
                if waits {
                    let key = self
                        .unwrap(&Vault::file_aad(&disk.token), disk.wrapped.bytes())?
                        .ok_or_else(|| refused("a file's key does not unwrap under the store's"))?;
                    if let Some((mem, odisk, keep)) = self.ord_envelope(ord, &disk, &key)? {
                        made = true;
                        self.ord_settled(ord, &mem, &odisk, keep)?;
                    }
                }
            }
            out.push((disk.token, disk.wrapped));
        }
        // The directory's own fsync, for the names of the envelopes made.
        // In the store's data file an envelope has no name of the
        // directory's: a segment's was synced through its own handle with
        // its index's ahead of it, and an index written behind its
        // segment's sync -- one an open composed again -- is covered by the
        // store's next sync of the data file and listed by the manifest
        // after it (`Maint::one_look`), as a plain store's is.
        if let Some(mut d) = held.take().filter(|_| made) {
            d.sync()?;
        }
        Ok(out)
    }

    /// The ordered index `ord` of the segment under `disk`, written as an
    /// envelope under the segment's token and `key` and synced, or in the
    /// store's data file left to a sync of that, where the store holds it in
    /// memory with none: the memory
    /// file, the envelope's place and whether the cache keeps the
    /// plaintext, for `ord_settled`. Nothing where the store holds no
    /// such file or it has its envelope.
    fn ord_envelope(
        &self,
        ord: &str,
        disk: &Disk,
        key: &Key,
    ) -> Result<Option<(Arc<Descriptor>, Disk, bool)>> {
        let e = self.files().get(ord).cloned();
        let Some(Entry {
            mem: Some(mem),
            disk: None,
            ..
        }) = e
        else {
            return Ok(None);
        };
        let odisk = Disk {
            kind: Kind::Ord,
            ..disk.clone()
        };
        let keep = self.keeps(&mem);
        // Under a temp name until it is written, and in a directory synced:
        // a manifest on the device may name the segment already, whose
        // token names the index, an envelope is taken by its header and
        // first piece alone, and a view of the index before this one may
        // still map the file the name has.
        let own = self.one().is_none();
        let tmp = odisk.tmp_name();
        mem.with(|f| self.write_envelope_at(f, &tmp, &odisk, key, own))?;
        Ok(Some((mem, odisk, keep)))
    }

    /// `ord`, whose envelope `ord_envelope` wrote, the envelope given its
    /// name and `ord` named by it and handed to the cache (`settled`), where
    /// the store still holds the memory file under that name; else the
    /// envelope is nobody's and goes. The rename and the naming are under
    /// one lock, as `remove`'s look for another holder of an envelope and
    /// its unlink are.
    fn ord_settled(
        &self,
        ord: &str,
        mem: &Arc<Descriptor>,
        odisk: &Disk,
        keep: bool,
    ) -> Result<()> {
        let mut files = self.files();
        if self.env_named(&mut files, ord, mem, odisk)? {
            self.settled(&mut files, ord, mem, odisk, keep)?;
        }
        Ok(())
    }

    /// The envelope written under `disk`'s temp name renamed to its name and
    /// `name` said to have it, where `files` still holds `mem` under `name`;
    /// else the envelope removed. Whether it was named. Under the table's
    /// lock, `files`, so that an unlink of a file that had the envelope's
    /// name before (`remove`) comes before both or after both, and takes
    /// the envelope before this one or none.
    fn env_named(
        &self,
        files: &mut Table,
        name: &str,
        mem: &Arc<Descriptor>,
        disk: &Disk,
    ) -> Result<bool> {
        let tmp = disk.tmp_name();
        if files.get(name).is_some_and(|e| e.over_mem(mem)) {
            self.env_rename(&tmp, &disk.name())
                .inspect_err(|_| drop(self.env_remove(&tmp)))?;
            Ok(files.kept(name, mem, disk))
        } else {
            // Removed while its envelope was written: nobody's.
            let _ = self.env_remove(&tmp);
            Ok(false)
        }
    }

    /// `seg`'s compact form, the file the store holds as `form`, written to
    /// the directory as an envelope beside the segment's, under the
    /// segment's token and key, and from there the cache's to give back
    /// and read again: `x-<token>.z`. Whether it was: a segment with no
    /// envelope yet has no token to write beside, and a form with no
    /// memory file has its envelope or is gone, each of which leaves the
    /// form as it is.
    ///
    /// The envelope is written under a temp name and renamed over the
    /// name, where a segment's is written in place: a segment's token is
    /// drawn for its one envelope, and a form file may be written again
    /// for the same segment -- in another coding, or after a page of the
    /// first failed a check -- while a reader still holds the view over
    /// the first, whose file a write in place would cut to nothing under
    /// it. No manifest names a form file: it is a function of its
    /// segment, found beside it at the next open (`companion`) and built
    /// again where it is missing or fails its checks, so the directory is
    /// never synced for it; the file is, before it has its name. A second
    /// envelope under one file's key meets no nonce of the first, each
    /// envelope's nonces being behind an id drawn for it (`crypt`).
    ///
    /// `cold` is a form file nothing reads yet, one built ahead of the
    /// controller's buy beside a raw form that fits: its plaintext is not
    /// taken into the store's cache, where it would stand in the raw
    /// form's place, and the kernel's cache of its envelope is written
    /// back and dropped, as a plain store drops such a file's pages
    /// (`zfile::BuildPlan::drop_output`).
    fn persist_form(
        &self,
        seg: &str,
        form: &str,
        cold: Option<&dyn Fn() -> bool>,
    ) -> Result<(bool, Dropped)> {
        // Outside the lock a segment's persist takes: a form file is one
        // builder's, and its envelope, megabytes on a thread at idle
        // priority, is not to stand in front of a seal's.
        let (sdisk, mem) = {
            let files = self.files();
            let Some(sdisk) = self.standing_disk(&files, seg) else {
                // No segment with an envelope: a form is of a segment
                // readers have, which has one, so this is one removed.
                return Ok((false, Dropped::default()));
            };
            match files.get(form) {
                Some(Entry {
                    mem: Some(mem),
                    disk: None,
                    ..
                }) => (sdisk, mem.clone()),
                _ => return Ok((false, Dropped::default())),
            }
        };
        let key = self
            .unwrap(&Vault::file_aad(&sdisk.token), sdisk.wrapped.bytes())?
            .ok_or_else(|| refused("a file's key does not unwrap under the store's"))?;
        let zdisk = Disk {
            kind: Kind::Form,
            ..sdisk
        };
        let keep = cold.is_none() && self.keeps(&mem);
        let tmp = zdisk.tmp_name();
        mem.with(|f| self.write_envelope_at(f, &tmp, &zdisk, &key, true))?;
        let mut dropped = Dropped::default();
        if let Some(skip) = cold {
            if let Ok(f) = self.env_open(&tmp) {
                // Written back, waited for by range, which asks for no
                // flush of the device, the clean pages dropped, and the
                // drop held to the kernel's count after it (`drop_held`):
                // a writeback that fails is the envelope's, and fails the
                // persist as its write would.
                dropped = f.drop_held(0, 0, skip).inspect_err(|_| {
                    let _ = self.env_remove(&tmp);
                })?;
            }
        }
        let mut files = self.files();
        let held = self.env_named(&mut files, form, &mem, &zdisk)?;
        if held {
            // Under the one lock with the naming above, as a segment's is.
            self.settled(&mut files, form, &mem, &zdisk, keep)?;
            // A build that read its file back made the view, whole.
            let viewed = files.get(form).and_then(|e| e.page.clone());
            if let (true, Some(p)) = (cold.is_some(), viewed) {
                p.forget(0, usize::try_from(p.size()).unwrap_or(usize::MAX));
            }
        }
        Ok((held, dropped))
    }

    /// The envelope of the segment `name` names, by that name or, where
    /// the segment stands under another by now, by its identity: the id
    /// and the covered sequence its name carries, which a promotion keeps
    /// when it gives the segment new fences (`Db::apply_promotion`), and
    /// which its ordered index's name is made of (`Db::ord_name_for`, as
    /// `persist_one` names the index), as the form file's is. A form file's build is handed its segment's name
    /// when it begins, and a promotion that gives an ordered run's last
    /// partition its upper fence renames that partition: looked up by the
    /// old name alone, a build that finished after the rename found no
    /// segment and wrote no envelope, and its file stayed in memory whole
    /// until the store closed, held by the cache and nothing it could give
    /// back.
    /// The vault counts each look that found the name gone
    /// (`Counts::forms_renamed`).
    fn standing_disk(&self, files: &Table, name: &str) -> Option<Disk> {
        let disk = |e: &Entry| e.disk.clone().filter(|d| d.kind == Kind::Seg);
        if let Some(e) = files.get(name) {
            return disk(e);
        }
        Counts::add(&self.counts.forms_renamed, 1);
        let of = seg_ident(name)?;
        files
            .iter()
            .filter(|(n, _)| seg_ident(n).as_ref() == Some(&of))
            .find_map(|(_, e)| disk(e))
    }

    /// The form file beside `seg` known to the store as `form`, where the
    /// directory holds one and the store does not know it yet: an open
    /// reads the segments its manifest names and nothing says which of
    /// them has a form file but the file. Whether the store holds `form`
    /// now.
    fn companion(&self, seg: &str, form: &str) -> bool {
        let mut files = self.files();
        if files.contains_key(form) {
            return true;
        }
        let Some(sdisk) = files
            .get(seg)
            .and_then(|e| e.disk.clone())
            .filter(|d| d.kind == Kind::Seg)
        else {
            return false;
        };
        let zdisk = Disk {
            kind: Kind::Form,
            ..sdisk
        };
        if !self.env_exists(&zdisk.name()) {
            return false;
        }
        // The view another name over the same envelope has already.
        let page = files.view_over(&zdisk);
        files.insert(
            form.to_string(),
            Entry {
                mem: None,
                page,
                disk: Some(zdisk),
            },
        );
        true
    }

    /// A segment a manifest names, with the envelope it is in, and its
    /// ordered index where the directory holds one: known to the store
    /// from here, and decrypted when something first reads it.
    fn adopt(&self, seg: &str, token: Token, wrapped: Wrapped, ord: Option<&str>) {
        let mut files = self.files();
        let disk = Disk {
            token,
            wrapped,
            kind: Kind::Seg,
        };
        if !files.contains_key(seg) {
            // The view another name over the same envelope has already.
            let page = files.view_over(&disk);
            files.insert(
                seg.to_string(),
                Entry {
                    mem: None,
                    page,
                    disk: Some(disk.clone()),
                },
            );
        }
        if let Some(ord) = ord {
            let odisk = Disk {
                kind: Kind::Ord,
                ..disk
            };
            if !files.contains_key(ord) && self.env_exists(&odisk.name()) {
                let page = files.view_over(&odisk);
                files.insert(
                    ord.to_string(),
                    Entry {
                        mem: None,
                        page,
                        disk: Some(odisk),
                    },
                );
            }
        }
    }

    /// `adopt` for every segment a manifest names, each with its ordered
    /// index's name, and the file its slot lists for it; a slot that lists
    /// more files or fewer than its manifest names is refused whole, since
    /// which file is whose is then nobody's to say.
    pub(crate) fn adopt_all(
        &self,
        segs: &[(String, Option<String>)],
        files: Vec<FileKey>,
    ) -> Result<()> {
        if segs.len() != files.len() {
            return Err(refused("manifest is truncated"));
        }
        for ((seg, ord), (token, wrapped)) in segs.iter().zip(files) {
            self.adopt(seg, token, wrapped, ord.as_deref());
        }
        Ok(())
    }

    /// Whether the directory holds a segment's envelope: for an open that
    /// read no slot, and so knows none of them.
    fn holds_segments(&self) -> Result<bool> {
        // A data file with anything past its head is a store's kept in
        // one file, whose envelopes only a slot lists the places of.
        if std::fs::metadata(self.real.join(onefile::NAME)).is_ok_and(|m| m.len() > onefile::HEAD) {
            return Ok(true);
        }
        for entry in std::fs::read_dir(&self.real).map_err(|e| said_at(e, "listing", &self.real))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if matches!(disk_parse(&name), Some((_, Kind::Seg))) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The path of `name`'s envelope in a store of files, where a slot read
    /// or a landing gave it one.
    fn envelope(&self, name: &str) -> Option<PathBuf> {
        let disk = self.files().get(name)?.disk.clone()?;
        self.one().is_none().then(|| self.real.join(disk.name()))
    }

    /// Whether `name`'s envelope -- the one a slot read named for it -- is
    /// in the directory.
    fn on_device(&self, name: &str) -> bool {
        self.files()
            .get(name)
            .and_then(|e| e.disk.clone())
            .is_some_and(|d| match self.one() {
                // Its place holding what the slot listed there
                // (`One::on_device`).
                Some(one) => matches!(one.on_device(&d.name()), Some(Ok(true))),
                None => self.real.join(d.name()).exists(),
            })
    }

    /// `place_reads_whole` of `name`'s envelope.
    fn place_reads_whole(&self, name: &str) -> Result<()> {
        if self.one().is_none() {
            return Ok(());
        }
        let disk = self.files().get(name).and_then(|e| e.disk.clone());
        let disk = disk.ok_or_else(|| Error::from(ErrorKind::NotFound))?;
        self.back_of(&disk)?.whole()
    }

    /// What the manifest of sequence `seq` that names `files` carries
    /// behind its own bytes where the store is kept in one file: the
    /// table's section, the place of each segment's envelope under the
    /// name its token gives it and, where a sync has covered them, of its
    /// ordered index's and its form file's (`One::image`). `None` for a
    /// store whose envelopes are files of the directory.
    pub(crate) fn places(&self, seq: u64, files: &[FileKey]) -> Result<Option<Vec<u8>>> {
        let Some(one) = self.one() else {
            return Ok(None);
        };
        let segs: Vec<String> = files.iter().map(|(t, _)| disk_name(t, Kind::Seg)).collect();
        let with: Vec<String> = files.iter().flat_map(|(t, _)| riders(t)).collect();
        one.image(seq, &segs, &with).map(Some)
    }

    /// What the table may hold beside each of the segments the store has
    /// under `segs` that has its envelope: `places`' second list for
    /// them, for the segment work's look at what no manifest lists yet
    /// (`Maint::one_look`).
    pub(crate) fn beside<'a>(&self, segs: impl Iterator<Item = &'a str>) -> Vec<String> {
        let files = self.files();
        segs.filter_map(|s| {
            files
                .get(s)
                .and_then(|e| e.disk.as_ref())
                .filter(|d| d.kind == Kind::Seg)
                .map(|d| d.token)
        })
        .flat_map(|t| riders(&t))
        .collect()
    }

    /// The ordered index of each segment in `segs` known to the store
    /// where its envelope is a file of the store's data file: for an open
    /// of a store kept in one file, whose table is made what the slot
    /// taken lists only once that slot is chosen, after the slots were
    /// read and their segments made known (`adopt`), when no index was
    /// there to be found.
    pub(crate) fn adopt_ords(&self, segs: &[(String, Option<String>)]) {
        let mut files = self.files();
        for (seg, ord) in segs {
            let (Some(ord), Some(disk)) = (ord, files.get(seg).and_then(|e| e.disk.clone())) else {
                continue;
            };
            let odisk = Disk {
                kind: Kind::Ord,
                ..disk
            };
            if !files.contains_key(ord) && self.env_exists(&odisk.name()) {
                files.insert(
                    ord.clone(),
                    Entry {
                        mem: None,
                        page: None,
                        disk: Some(odisk),
                    },
                );
            }
        }
    }

    /// Every envelope in the directory that no file of the store is in,
    /// removed: one a crash came after and no manifest named, as a plain
    /// store sweeps a segment its manifest does not name. For the open,
    /// once the manifests have been read.
    ///
    /// And the marker's temp name, which a creation's crash or a rewrap
    /// leaves and which holds nothing a marker does not: here, where the
    /// open holds the store's lock and has checked its slots, and not in
    /// `open`, which runs before the lock, so that an open refused beside
    /// a live store writes nothing in its directory. The name is a rewrap's
    /// while it holds the marker's exclusion (`marker_excl`), and is left to
    /// the next open then.
    pub(crate) fn sweep(&self) -> Result<usize> {
        self.sweep_as(false)
    }

    /// Whether `sweep` would remove anything, read with nothing removed:
    /// an open decides its refusals before it sweeps (`Db::open`).
    pub(crate) fn sweep_due(&self) -> bool {
        self.sweep_as(true).map_or(true, |n| n > 0)
    }

    /// Whether `name` goes from the table with no file under it: it has none,
    /// or one that a name `kept` answers for is over too, as the name a
    /// promotion replaced and the one it gave are.
    pub(crate) fn name_alone(&self, name: &str, kept: &dyn Fn(&str) -> bool) -> bool {
        let files = self.files();
        let disk = files.get(name).and_then(|e| e.disk.as_ref());
        if disk.is_some_and(|d| files.over(d).iter().any(|n| kept(n))) {
            return true;
        }
        drop(files);
        self.len(name)
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
    }

    /// `sweep`, or with `dry` the count of what it would remove.
    fn sweep_as(&self, dry: bool) -> Result<usize> {
        let gone = |p: &Path| {
            if dry {
                p.exists()
            } else {
                std::fs::remove_file(p).is_ok()
            }
        };
        // The marker's temp name and a stray data file are counted only
        // as due: `swept` counts the envelopes.
        let mut due = self.sweep_marker_temp(&gone)?;
        // A data file beside a store that is not kept in one is nobody's:
        // a creation's that never wrote its manifest. One that holds
        // anything beside no slot was refused before this
        // (`holds_segments`).
        if self.one().is_none() {
            due += usize::from(gone(&self.real.join(onefile::NAME)));
        }
        let files = self.files();
        debug_assert!(files.indexed(), "a file missing from the table's index");
        let mut swept = 0;
        for entry in std::fs::read_dir(&self.real).map_err(|e| said_at(e, "listing", &self.real))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if envelope_temp(&name) {
                if gone(&self.real.join(&name)) {
                    swept += 1;
                }
                continue;
            }
            let Some((token, kind)) = disk_parse(&name) else {
                continue;
            };
            // A form file is held by its segment as well as by its own
            // name: the store learns of it where it is first attached
            // (`companion`), which is after this.
            let held = |kind: Kind| files.over.contains_key(&(token, kind.byte()));
            if !(held(kind) || kind == Kind::Form && held(Kind::Seg))
                && gone(&self.real.join(&name))
            {
                swept += 1;
            }
        }
        if dry {
            return Ok(swept + due);
        }
        Counts::add(&self.counts.swept, swept as u64);
        Ok(swept)
    }

    /// The marker's temp name handed to `gone`: how many it answered for.
    fn sweep_marker_temp(&self, gone: &dyn Fn(&Path) -> bool) -> Result<usize> {
        // The temporary name is a writer's while the writer holds the
        // marker's exclusion: a rewrap beside this open is between its
        // write and its rename. Where another holds it the name is left to
        // the next open.
        Ok(match marker_excl_now(&self.real)? {
            Some(_excl) => usize::from(gone(&self.real.join(format!("{MARKER}.tmp")))),
            None => 0,
        })
    }

    /// The part of `sweep` that rests on no slot's word: the temp names an
    /// envelope is written under (`envelope_temp`) and the marker's, removed ahead
    /// of what the open writes.
    #[cold]
    #[inline(never)]
    fn sweep_temps(&self) -> Result<()> {
        self.sweep_marker_temp(&|p| std::fs::remove_file(p).is_ok())?;
        let mut swept = 0;
        for entry in std::fs::read_dir(&self.real).map_err(|e| said_at(e, "listing", &self.real))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if envelope_temp(&name) && std::fs::remove_file(self.real.join(&name)).is_ok() {
                swept += 1;
            }
        }
        Counts::add(&self.counts.swept, swept);
        Ok(())
    }

    // -- the manifest ----------------------------------------------------

    /// A manifest's bytes sealed for its slot, with the envelope and the
    /// wrapped key of each segment it names behind them:
    /// `SUPDBMAE\x02 | u64 seq | u32 len | salt | nonce | ciphertext | tag`,
    /// sealed under a key of the slot's own (`seal_store`), the plaintext
    /// being `u32 len | manifest | place | (token | u8 len | wrapped key)*`
    /// and the sequence, which is in the clear, bound by the tag. `place`
    /// is where in the log what the slot covers, every commit below
    /// `covered`, ends (`Place`, `place_bytes`): an open reads the log from
    /// there and nothing of it before.
    pub(crate) fn seal_manifest(
        &self,
        seq: u64,
        manifest: &[u8],
        files: &[FileKey],
        covered: u64,
        needs_log: u64,
    ) -> Result<Vec<u8>> {
        let place = lock(&self.places).of_slot(covered, needs_log);
        let mut body = crypt::Wiped(Vec::with_capacity(
            4 + manifest.len() + PLACE_BYTES + files.len() * (17 + WRAPPED),
        ));
        body.0
            .extend_from_slice(&(manifest.len() as u32).to_le_bytes());
        body.0.extend_from_slice(manifest);
        body.0.extend_from_slice(&place_bytes(place.as_ref()));
        for (token, wrapped) in files {
            body.0.extend_from_slice(token);
            body.0.push(wrapped.bytes().len() as u8);
            body.0.extend_from_slice(wrapped.bytes());
        }
        let sealed = self.seal_store(&slot_aad(seq), &body.0)?;
        let mut out = Vec::with_capacity(SLOT_HEAD + sealed.len());
        out.extend_from_slice(SLOT_MAGIC);
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&(sealed.len() as u32).to_le_bytes());
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    /// A slot's manifest and the files behind it, or the reason it is not
    /// one: a slot torn, changed, or sealed under another store's key. A
    /// slot of v0.1.0's (`SLOT_MAGIC_V1`) is read as it was written.
    pub(crate) fn open_manifest(&self, slot: &[u8]) -> Result<SlotOpened> {
        let v1 = slot.len() >= SLOT_HEAD && &slot[..SLOT_MAGIC.len()] == SLOT_MAGIC_V1;
        if !v1 && (slot.len() < SLOT_HEAD || &slot[..SLOT_MAGIC.len()] != SLOT_MAGIC) {
            // A sealed slot of a later layout, its version byte past this
            // one's, is a newer release's and not a torn write: refused
            // as one, as a plain slot's is (`manifest_parse`), so the
            // slot beside it, the state before that release's publish,
            // is not taken for the store.
            let head = &SLOT_MAGIC[..SLOT_MAGIC.len() - 1];
            if slot.len() >= SLOT_MAGIC.len()
                && &slot[..head.len()] == head
                && slot[head.len()] > SLOT_MAGIC[head.len()]
            {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!(
                        "sealed manifest version {} is a newer release's; this release reads up to {}",
                        slot[head.len()],
                        SLOT_MAGIC[head.len()]
                    ),
                ));
            }
            return Err(refused("manifest magic is wrong"));
        }
        let seq = u64::from_le_bytes(slot[9..17].try_into().unwrap());
        let len = u32::from_le_bytes(slot[17..21].try_into().unwrap()) as usize;
        let sealed = slot
            .get(SLOT_HEAD..SLOT_HEAD + len)
            .ok_or_else(|| refused("manifest is truncated"))?;
        let body = if v1 {
            unseal(self.store_v2()?, &slot_aad(seq), sealed)?
        } else {
            self.unseal_store(&slot_aad(seq), sealed)?
        }
        .ok_or_else(|| refused("manifest failed its check"))?;
        let body = &body.0;
        let short = || refused("manifest is truncated");
        let mlen = u32::from_le_bytes(body.get(..4).ok_or_else(short)?.try_into().unwrap());
        let manifest = body.get(4..4 + mlen as usize).ok_or_else(short)?;
        let mut rest = &body[4 + mlen as usize..];
        let mut log = None;
        if !v1 {
            let head = rest.get(..PLACE_BYTES).ok_or_else(short)?;
            log = place_of(head)
                .ok_or_else(|| refused("manifest's place in the log is malformed"))?;
            rest = &rest[PLACE_BYTES..];
        }
        let mut files = Vec::new();
        while !rest.is_empty() {
            let token: Token = rest.get(..16).ok_or_else(short)?.try_into().unwrap();
            let (wlen, at) = if v1 {
                (WRAPPED_V2, 16)
            } else {
                (usize::from(*rest.get(16).ok_or_else(short)?), 17)
            };
            let wrapped = rest
                .get(at..at + wlen)
                .and_then(Wrapped::read)
                .ok_or_else(short)?;
            files.push((token, wrapped));
            rest = &rest[at + wlen..];
        }
        Ok((manifest.to_vec(), files, log))
    }

    /// A test's: the sealed `slot` with what it seals changed by `f`, sealed
    /// again.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn resealed(&self, slot: &[u8], f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let seq = u64::from_le_bytes(slot[9..17].try_into().unwrap());
        let body = self.unseal_store(&slot_aad(seq), &slot[SLOT_HEAD..]);
        let mut body = body.unwrap().expect("a slot of the store's");
        f(&mut body.0);
        let sealed = self.seal_store(&slot_aad(seq), &body.0).unwrap();
        let mut out = slot[..SLOT_HEAD].to_vec();
        out[SLOT_HEAD - 4..].copy_from_slice(&(sealed.len() as u32).to_le_bytes());
        out.extend_from_slice(&sealed);
        out
    }

    // -- the log -------------------------------------------------------

    /// The log's place at sequence `seq` noted (`Place`): every record
    /// before `place` holds sequences below `seq` alone.
    pub(crate) fn note_place(&self, seq: u64, place: Place) {
        lock(&self.places).at.insert(seq, place);
    }

    /// The place before the first record of a log file noted: what a slot
    /// that needs that file and none before it says, where the place it
    /// covers to is in one it lets go (`Places::of_slot`).
    pub(crate) fn note_head(&self, head: Place) {
        lock(&self.places).heads.insert(head.id, head);
    }

    /// The log file `id` synced by this process, for every place in it and
    /// its head, noted before or after: a slot written from here says so
    /// (`Place::synced`).
    pub(crate) fn note_log_synced(&self, id: u64) {
        lock(&self.places).synced.insert(id);
    }

    /// A test's: the place a slot that covers up to `covered` and needs the
    /// log from the file `needs_log` on would say. Its one caller is a Linux
    /// test's.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn place_of_slot(&self, covered: u64, needs_log: u64) -> Option<Place> {
        lock(&self.places).of_slot(covered, needs_log)
    }

    /// A test's: the nearest place noted at `seq` or below it, where a walk of
    /// the log for the records from `seq` on begins. Its callers are Linux
    /// tests'.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn place_for(&self, seq: u64) -> Option<Place> {
        lock(&self.places).of(seq)
    }

    /// The cipher of a log file begun now as of `kind`, after the history
    /// `link` ends, and the wrap its header holds: a key drawn for the file
    /// and wrapped under the store's, bound to the file's id, its kind and
    /// its link. The cipher keeps the key wrapped as of `chained` too, for
    /// the header to be written whole as of that kind
    /// (`LogCipher::chained`).
    pub(crate) fn log_begin(
        &self,
        id: u64,
        kind: u8,
        chained: u8,
        link: Link,
    ) -> Result<(LogCipher, Wrapped)> {
        let key = Key::draw()?;
        let wrapped = self.wrap(&log_aad_bound(id, kind, &link), &key)?;
        let as_chained = self.wrap(&log_aad_bound(id, chained, &link), &key)?;
        Ok((
            LogCipher::new(
                (self.data)(key.bytes())?,
                id,
                as_chained,
                Some(link),
                self.pager.clone(),
            )?,
            wrapped,
        ))
    }

    /// `log_begin` as v0.1.0 began a file, for a test of what this release
    /// makes of one: no link, and the wrap under the store's key itself.
    #[cfg(all(test, feature = "cipher", target_os = "linux"))]
    pub(crate) fn log_begin_v2(&self, id: u64, kind: u8) -> Result<(LogCipher, Wrapped)> {
        let key = Key::draw()?;
        let wrapped = self.wrap_v2(&log_aad(id, kind), &key)?;
        let enc = self
            .log_resume(id, kind, kind, None, wrapped.bytes())?
            .ok_or_else(|| Error::other("a wrap just made does not open"))?;
        Ok((enc, wrapped))
    }

    /// The cipher of the log file `id` from the wrapped key in its header,
    /// where it is this store's key for that file wrapped as of `kind` and
    /// the header's `link` -- none for a header of v0.1.0's form -- and
    /// nothing where it is not. An error is the cipher's own, never the
    /// key's.
    pub(crate) fn log_resume(
        &self,
        id: u64,
        kind: u8,
        chained: u8,
        link: Option<Link>,
        wrapped: &[u8],
    ) -> Result<Option<LogCipher>> {
        let of = |k| match &link {
            Some(l) => log_aad_bound(id, k, l).to_vec(),
            None => log_aad(id, k).to_vec(),
        };
        let Some(key) = self.unwrap(&of(kind), wrapped)? else {
            return Ok(None);
        };
        let as_chained = match link {
            Some(_) => self.wrap(&of(chained), &key)?,
            None => self.wrap_v2(&of(chained), &key)?,
        };
        Ok(Some(LogCipher::new(
            (self.data)(key.bytes())?,
            id,
            as_chained,
            link,
            self.pager.clone(),
        )?))
    }
}

#[cfg(feature = "cipher")]
impl Counts {
    #[cfg(feature = "cipher")]
    fn add(c: &AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }

    #[cfg(feature = "cipher")]
    fn read(&self, files: u64, cache: pager::PagerCounts) -> CipherCounts {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        CipherCounts {
            files,
            persisted: get(&self.persisted),
            persisted_bytes: get(&self.persisted_bytes),
            adopted: get(&self.adopted),
            left: get(&self.left),
            swept: get(&self.swept),
            late: get(&self.late),
            expected: get(&self.expected),
            looked_past: get(&self.looked_past),
            secret_maps: pager::secret::counts().0,
            secret_unlocked: pager::secret::counts().1,
            cache,
        }
    }
}

/// What a store under a cipher has done with it since it was opened
/// (`Db::cipher_counts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CipherCounts {
    /// The store's files in a writer's hands now: a file being written, or
    /// written and not yet in the directory as its envelope. Each is a
    /// memory file with a descriptor of its own until it is.
    pub files: u64,
    /// Files written to the directory as envelopes, and the plaintext
    /// bytes sealed into them.
    pub persisted: u64,
    /// The plaintext bytes sealed into those envelopes.
    pub persisted_bytes: u64,
    /// Files whose plaintext the cache took whole from their writer, there
    /// being room for it, and files it left to be read from their
    /// envelopes.
    pub adopted: u64,
    /// Files the cache left to be read from their envelopes.
    pub left: u64,
    /// Envelopes no manifest named, removed at the open.
    pub swept: u64,
    /// Segments whose envelope was written by the manifest that names
    /// them, on the thread every landing goes through: a file is sealed
    /// where it is finished, by the seal, the run or the merge that wrote
    /// it, and this counts the ones that were not -- a piece renamed
    /// while its writer was on its way to seal it.
    pub late: u64,
    /// The bytes the store's writers announced before they wrote them: a
    /// merge's outputs and a form file's build, each said where its file
    /// was opened, for the cache to give way ahead of.
    pub expected: u64,
    /// Records the walk of a sealed log at an open took past one that
    /// failed its check: a torn record in the middle of a log v0.1.0 left,
    /// with records the manifest covers behind it. An open of a store this
    /// release has written a manifest of reads no covered record and counts
    /// none.
    pub looked_past: u64,
    /// The mappings the process made for its keys and the ciphers made of
    /// them (`pager::secret`), each left out of a core file, and of those
    /// the ones whose lock against swap the platform refused
    /// (`RLIMIT_MEMLOCK`): a key in one of them can reach swap. Of the
    /// process, not of this store.
    pub secret_maps: u64,
    /// Those of the mappings whose lock against swap the platform
    /// refused.
    pub secret_unlocked: u64,
    /// The cache the store reads through: what it may hold and holds, and
    /// what it has decrypted and given back.
    pub cache: PagerCounts,
}

#[cfg(feature = "cipher")]
const SLOT_MAGIC: &[u8; 9] = b"SUPDBMAE\x02";
/// v0.1.0's slot: sealed under the store's key itself, each file's wrap of
/// sixty bytes and no length before it.
#[cfg(feature = "cipher")]
const SLOT_MAGIC_V1: &[u8; 9] = b"SUPDBMAE\x01";
#[cfg(feature = "cipher")]
const SLOT_HEAD: usize = 9 + 8 + 4;

#[cfg(feature = "cipher")]
fn slot_aad(seq: u64) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[..8].copy_from_slice(b"manifest");
    a[8..].copy_from_slice(&seq.to_le_bytes());
    a
}

/// What a log file's wrapped key is bound to: the file's id, and the kind
/// its header says, which decides what a gap at the file's start means.
#[cfg(feature = "cipher")]
fn log_aad(id: u64, kind: u8) -> [u8; 13] {
    let mut a = [0u8; 13];
    a[..4].copy_from_slice(b"log\0");
    a[4..12].copy_from_slice(&id.to_le_bytes());
    a[12] = kind;
    a
}

/// What a log file of this layout's wrapped key is bound to: as
/// `log_aad`, and the file's link to the one before it (`Link`).
#[cfg(feature = "cipher")]
fn log_aad_bound(id: u64, kind: u8, link: &Link) -> [u8; 29] {
    let mut a = [0u8; 29];
    a[..4].copy_from_slice(b"logb");
    a[4..12].copy_from_slice(&id.to_le_bytes());
    a[12] = kind;
    a[13..].copy_from_slice(link);
    a
}

/// A log file's link to the history before it: the tag of the last record
/// sealed into the file before it, or that file's own link where it held
/// none; zeroes for the store's first. Written in a file's header and
/// bound to its key's wrap, and what the file's first record is sealed
/// after (`LogCipher::aad`), so a file put after a history it was not
/// written after does not open there (`Wal::replay`).
pub(crate) type Link = [u8; TAG];

/// The link of a store's first log file, and what a record of a file of
/// v0.1.0's form, whose tag covers no record before it, is opened after.
#[cfg(feature = "cipher")]
pub(crate) const NO_LINK: Link = [0; TAG];

/// A place in a sealed log: between two records, or before a file's first.
/// A slot says one, where what it covers ends, and the open reads the log
/// from there: nothing of a covered record is read, so nothing that befell
/// one -- a tear, a hole of any length -- is asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    /// The log file.
    pub(crate) id: u64,
    /// That file's own link; none for a file of v0.1.0's form.
    pub(crate) own: Option<Link>,
    /// Where in the file's stream the record before the place ends.
    pub(crate) at: u64,
    /// The tag of that record, or before a file's first the file's link:
    /// what the record or the file after the place was sealed after.
    pub(crate) tag: Link,
    /// Whether every record behind the place holds a sequence the place
    /// was taken for or one above it. A log that held commits below it in
    /// the process then (`Wal::spill`) may write them behind the place.
    pub(crate) exact: bool,
    /// Whether a sync of the file had returned when the slot was written, of
    /// a place a slot says, or when the place was taken: a power cut after
    /// that does not take the file's header.
    pub(crate) synced: bool,
}

/// A place's bytes in a slot: a byte of flags, then the file's id, its
/// link, the offset and the tag, zeroes where there is none.
#[cfg(feature = "cipher")]
const PLACE_BYTES: usize = 1 + 8 + TAG + 8 + TAG;
/// The flags of a place's first byte: a place is said, the file has a link,
/// the place is exact, and the file was synced. Any other bit is refused.
#[cfg(feature = "cipher")]
const PLACE_SAID: u8 = 0x80;
#[cfg(feature = "cipher")]
const PLACE_LINKED: u8 = 2;
#[cfg(feature = "cipher")]
const PLACE_EXACT: u8 = 4;
#[cfg(feature = "cipher")]
const PLACE_SYNCED: u8 = 8;

#[cfg(feature = "cipher")]
fn place_bytes(place: Option<&Place>) -> [u8; PLACE_BYTES] {
    let mut b = [0u8; PLACE_BYTES];
    if let Some(p) = place {
        b[0] = PLACE_SAID;
        if p.own.is_some() {
            b[0] |= PLACE_LINKED;
        }
        if p.exact {
            b[0] |= PLACE_EXACT;
        }
        if p.synced {
            b[0] |= PLACE_SYNCED;
        }
        b[1..9].copy_from_slice(&p.id.to_le_bytes());
        b[9..25].copy_from_slice(&p.own.unwrap_or_default());
        b[25..33].copy_from_slice(&p.at.to_le_bytes());
        b[33..].copy_from_slice(&p.tag);
    }
    b
}

/// What `place_bytes` wrote, none for no place; nothing for bytes it does
/// not write.
#[cfg(feature = "cipher")]
fn place_of(b: &[u8]) -> Option<Option<Place>> {
    if b.iter().all(|&x| x == 0) {
        return Some(None);
    }
    let flags = PLACE_SAID | PLACE_LINKED | PLACE_EXACT | PLACE_SYNCED;
    if b[0] & PLACE_SAID == 0 || b[0] & !flags != 0 {
        return None;
    }
    let own: Link = b[9..25].try_into().unwrap();
    Some(Some(Place {
        id: u64::from_le_bytes(b[1..9].try_into().unwrap()),
        own: (b[0] & PLACE_LINKED != 0).then_some(own),
        at: u64::from_le_bytes(b[25..33].try_into().unwrap()),
        tag: b[33..PLACE_BYTES].try_into().unwrap(),
        exact: b[0] & PLACE_EXACT != 0,
        synced: b[0] & PLACE_SYNCED != 0,
    }))
}

/// The places of the log the store has noted, by the sequence each was
/// taken for (`Vault::note_place`).
#[cfg(feature = "cipher")]
#[derive(Default)]
struct Places {
    at: std::collections::BTreeMap<u64, Place>,
    /// The sequence of the place the last slot said: those below it are
    /// nobody's, since no slot written later covers less.
    said: u64,
    /// The head of each log file a slot may come to need, by its id
    /// (`Vault::note_head`).
    heads: std::collections::BTreeMap<u64, Place>,
    /// The log files a sync of this process's has covered
    /// (`Vault::note_log_synced`), of those a slot may come to need.
    synced: std::collections::BTreeSet<u64>,
}

#[cfg(feature = "cipher")]
impl Places {
    fn of(&self, seq: u64) -> Option<Place> {
        self.at.range(..=seq).next_back().map(|(&s, &p)| Place {
            exact: p.exact && s == seq,
            ..p
        })
    }

    /// The place a slot that covers up to `covered`, and needs the log file
    /// `needs_log` and those after it, says. Where the place noted is in a
    /// file before that one, no file between them holds a record past it,
    /// and the slot says the head of the file it needs: a place in a file
    /// that goes would leave the open to tell files of no record, retired,
    /// from files of the history lost (`Wal::walk_of`). A file a power loss
    /// left with nothing in it has no head (`Wal::note_heads`), and the slot
    /// says the next one's, which follows the same record: that no record
    /// stands between them is what its tag says.
    ///
    /// Said here and not noted where the file is begun, whose name may not
    /// be on the device yet: a slot that said its head while the file before
    /// it stands would refuse, after a power cut that took the name, a store
    /// that lost nothing. A slot that needs the file refuses without it
    /// whatever place it says.
    fn of_slot(&mut self, covered: u64, needs_log: u64) -> Option<Place> {
        let said = self.said;
        self.at.retain(|&s, _| s >= said);
        if let Some((&s, _)) = self.at.range(..=covered).next_back() {
            self.said = s;
        }
        self.heads.retain(|&id, _| id >= needs_log);
        self.synced.retain(|&id| id >= needs_log);
        let place = self.of(covered)?;
        if place.id >= needs_log {
            return Some(self.with_sync(place));
        }
        let head = self.heads.range(needs_log..).next().map(|(_, h)| h);
        debug_assert!(
            cfg!(supdb_guided) || head.is_some_and(|h| h.tag == place.tag),
            "{head:?} is the first head noted from file {needs_log} on, and does not follow \
             {place:?}, which a slot covers to {covered}"
        );
        Some(head.filter(|h| h.tag == place.tag).map_or(place, |&head| {
            self.with_sync(Place {
                exact: place.exact,
                ..head
            })
        }))
    }

    /// `p`, on the device where a sync of its file since it was noted says
    /// so.
    fn with_sync(&self, p: Place) -> Place {
        Place {
            synced: p.synced || self.synced.contains(&p.id),
            ..p
        }
    }
}

/// What precedes a record's ciphertext in a log: its length and its nonce.
#[cfg(feature = "cipher")]
pub(crate) const RECORD_HEAD: usize = 4 + NONCE;

/// A sealed log's stream as its records are read: a file's bytes as they
/// stand, or a file laid in pages, each of `page` bytes and behind a header
/// of `skip` bytes that is none of the stream's -- in the first page behind
/// the file's own header of `head` bytes, which is the stream's -- read
/// where it lies. An offset here is the stream's.
///
/// A paged log was first read as a copy of its stream, a buffer the size
/// of the file ahead of the buffer its records are opened into, and an
/// open paid a fresh page's fault for every page of it.
#[cfg(feature = "cipher")]
pub(crate) struct LogStream<'a> {
    file: &'a [u8],
    /// `(head, page, skip)` of a paged file.
    paged: Option<(usize, usize, usize)>,
    len: usize,
}

#[cfg(feature = "cipher")]
impl<'a> LogStream<'a> {
    /// The stream that is `file`.
    #[cfg(feature = "cipher")]
    pub(crate) fn whole(file: &'a [u8]) -> LogStream<'a> {
        LogStream {
            file,
            paged: None,
            len: file.len(),
        }
    }

    /// The stream of `file`, laid in pages.
    #[cfg(feature = "cipher")]
    pub(crate) fn laid(file: &'a [u8], head: usize, page: usize, skip: usize) -> LogStream<'a> {
        let mut len = head.min(file.len());
        let mut f = head + skip;
        while f < file.len() {
            let e = ((f / page + 1) * page).min(file.len());
            len += e - f;
            f = e + skip;
        }
        LogStream {
            file,
            paged: Some((head, page, skip)),
            len,
        }
    }

    /// The stream's length.
    #[cfg(feature = "cipher")]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Where in the file the stream's byte at `s` stands.
    #[cfg(feature = "cipher")]
    fn spot(&self, s: usize) -> usize {
        let Some((head, page, skip)) = self.paged else {
            return s;
        };
        let room = page - skip;
        if s < head {
            s
        } else if s < room {
            s + skip
        } else {
            let past = s - room;
            (past / room + 1) * page + skip + past % room
        }
    }

    /// Where the stretch of stream that holds the file's offset `f` ends
    /// in the file: at the file's own header's end, a page's, or the file's.
    #[cfg(feature = "cipher")]
    fn stretch(&self, f: usize) -> usize {
        match self.paged {
            None => self.file.len(),
            Some((head, _, _)) if f < head => head.min(self.file.len()),
            Some((_, page, _)) => ((f / page + 1) * page).min(self.file.len()),
        }
    }

    /// The stream from `a` to `b`, which it holds, handed to `out` a
    /// stretch at a time.
    #[cfg(feature = "cipher")]
    fn extend(&self, a: usize, b: usize, out: &mut dyn FnMut(&[u8])) {
        let skip = self.paged.map_or(0, |(_, _, skip)| skip);
        let (mut f, mut n) = (self.spot(a), b - a);
        while n > 0 {
            let e = self.stretch(f);
            let take = n.min(e - f);
            out(&self.file[f..f + take]);
            n -= take;
            f = e + skip;
        }
    }

    /// `N` bytes of the stream at `s`, which it holds.
    #[cfg(feature = "cipher")]
    fn get<const N: usize>(&self, s: usize) -> [u8; N] {
        let f = self.spot(s);
        if f + N <= self.stretch(f) {
            return self.file[f..f + N].try_into().unwrap();
        }
        let mut v = Vec::with_capacity(N);
        self.extend(s, s + N, &mut |b| v.extend_from_slice(b));
        v.try_into().unwrap()
    }

    /// The tag of the record that ends at the stream's `end`, which it
    /// holds.
    #[cfg(feature = "cipher")]
    pub(crate) fn tag_before(&self, end: usize) -> Link {
        self.get::<TAG>(end - TAG)
    }

    /// The stream whole: the file where it is the stream, and a copy of it
    /// from between its headers where it is paged.
    #[cfg(feature = "cipher")]
    fn all(&self) -> std::borrow::Cow<'a, [u8]> {
        if self.paged.is_none() {
            return std::borrow::Cow::Borrowed(self.file);
        }
        let mut v = Vec::with_capacity(self.len);
        self.extend(0, self.len, &mut |b| v.extend_from_slice(b));
        std::borrow::Cow::Owned(v)
    }
}

/// No build without the cipher seals its log (`cipher`): a log's cipher is
/// a type nothing makes there, and every branch on one is removed.
#[cfg(not(feature = "cipher"))]
#[derive(Debug)]
pub(crate) enum LogCipher {}

#[cfg(not(feature = "cipher"))]
impl LogCipher {
    pub(crate) fn chained(&self) -> &[u8] {
        match *self {}
    }
    pub(crate) fn id(&self) -> u64 {
        match *self {}
    }
    pub(crate) fn link(&self) -> Option<Link> {
        match *self {}
    }
    pub(crate) fn next_link(&self) -> Link {
        match *self {}
    }
    pub(crate) fn refused(&self) -> Result<()> {
        match *self {}
    }
    pub(crate) fn resume_after(&mut self, _tag: Link) {
        match *self {}
    }
}

/// A log file's cipher: the file's own key, and the nonces of the records
/// this open of it writes -- eight bytes drawn at the open and a count, so
/// a file reopened after a crash never meets a nonce its torn tail used.
#[cfg(feature = "cipher")]
pub(crate) struct LogCipher {
    aead: SecretAead,
    id: u64,
    nonces: Nonces,
    /// The file's key wrapped as of the chained kind, which the header is
    /// written with where a loose file is chained (`Wal::chain`).
    chained: Wrapped,
    /// The file's link to the history before it, where its header is of
    /// this layout (`Link`).
    link: Option<Link>,
    /// The tag of the last record sealed into the file, or where none has
    /// been, the file's link: the next file's link (`LogCipher::next_link`).
    last: Link,
    /// The store's cache, whose word on a read that failed its check the
    /// log is held to before it seals a record (`seal_into`).
    pager: Arc<Pager>,
}

#[cfg(feature = "cipher")]
impl LogCipher {
    #[cfg(feature = "cipher")]
    fn new(
        aead: SecretAead,
        id: u64,
        chained: Wrapped,
        link: Option<Link>,
        pager: Arc<Pager>,
    ) -> Result<LogCipher> {
        Ok(LogCipher {
            aead,
            id,
            nonces: Nonces::new()?,
            chained,
            link,
            last: link.unwrap_or_default(),
            pager,
        })
    }

    /// The file's link to the history before it, where its header is of
    /// this layout.
    pub(crate) fn link(&self) -> Option<Link> {
        self.link
    }

    /// The place before the file's first record, which stands at `at` of its
    /// stream; none for a file whose header holds no link.
    pub(crate) fn head(&self, at: u64, synced: bool) -> Option<Place> {
        self.link.map(|link| Place {
            id: self.id,
            own: Some(link),
            at,
            tag: link,
            exact: false,
            synced,
        })
    }

    /// The link of the file begun after this one: the tag of the last
    /// record sealed into this one, or its own link where it held none.
    pub(crate) fn next_link(&self) -> Link {
        self.last
    }

    /// The last record of the file, as an open's walk found it, the one
    /// the file is appended after: its tag, the next file's link.
    pub(crate) fn resume_after(&mut self, tag: Link) {
        self.last = tag;
    }

    /// The id of the file the cipher is of.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// The file's key wrapped as of the chained kind.
    pub(crate) fn chained(&self) -> &[u8] {
        self.chained.bytes()
    }

    /// What a record's tag covers beside its bytes: the file, where in it
    /// the record lies, its length, and `prev`, the tag of the record
    /// before it or, for a file's first, the file's link -- a record moved,
    /// repeated or cut is not the record, and one that follows another
    /// than it was sealed after does not open there. The bytes, and how
    /// many of them: a file of v0.1.0's form, which has no link, leaves
    /// `prev` out.
    fn aad(&self, at: u64, len: u32, prev: &Link) -> ([u8; 36], usize) {
        let mut a = [0u8; 36];
        a[..8].copy_from_slice(&self.id.to_le_bytes());
        a[8..16].copy_from_slice(&at.to_le_bytes());
        a[16..20].copy_from_slice(&len.to_le_bytes());
        a[20..].copy_from_slice(prev);
        (a, if self.link.is_some() { 36 } else { 20 })
    }

    /// The failure a read of the store met, if one has (`Pager::check`):
    /// what a log that holds its commits answers before it holds one, as
    /// `seal_into` does before it seals one.
    pub(crate) fn refused(&self) -> Result<()> {
        self.pager.check()
    }

    /// `plain` as the record that lands at `at` in the file, into `out`:
    /// `len u32 | nonce | ciphertext | tag`.
    pub(crate) fn seal_into(&mut self, at: u64, plain: &[u8], out: &mut Vec<u8>) -> Result<()> {
        // A store whose read met a changed byte writes nothing more to its
        // log: the record is refused with the read's failure, as every
        // operation after it is (`Pager::check`), so nothing a caller gives
        // it is acknowledged over it.
        self.pager.check()?;
        let len = u32::try_from(plain.len()).map_err(|_| {
            Error::new(
                ErrorKind::InvalidInput,
                "a commit too large for one log record",
            )
        })?;
        let nonce = self.nonces.take()?;
        out.clear();
        out.reserve(RECORD_HEAD + plain.len() + TAG);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(plain);
        let (aad, n) = self.aad(at, len, &self.last);
        let tag = pager::caught("encrypted", || {
            Ok(self
                .aead
                .encrypt(&nonce, &aad[..n], &mut out[RECORD_HEAD..]))
        })?;
        out.extend_from_slice(&tag);
        self.last = tag;
        Ok(())
    }

    /// The records of a log file's bytes from `from` on, decrypted and
    /// appended to `plain` one after another until the first that is not
    /// whole or fails its check, which is where the log ends; and for each,
    /// where its plaintext ends in `plain` and where it ends in the file.
    /// A file's unwritten tail reads as zeroes, a record of no bytes whose
    /// tag is zeroes, and it is the tag that refuses it: nothing here asks
    /// what a length is. `after` is what the first of them follows, the
    /// tag of the record before `from` or the file's link.
    pub(crate) fn open_records(
        &self,
        file: &LogStream<'_>,
        from: usize,
        after: Link,
        plain: &mut PlainBuf,
    ) -> Result<Opened> {
        let mut o = Opened {
            ends: Vec::new(),
            stop: from,
            tag: after,
            last: None,
        };
        self.open_on_from(file, &mut o, plain)?;
        Ok(o)
    }

    /// `open_records`' walk gone on from `o.stop`, `o` extended to where
    /// it ends.
    fn open_on_from(
        &self,
        file: &LogStream<'_>,
        o: &mut Opened,
        plain: &mut PlainBuf,
    ) -> Result<()> {
        let mut p = o.stop;
        while let Some(end) = self.open_record(file, p, &o.tag, plain)? {
            o.ends.push((plain.len(), end as u64));
            o.last = Some(p);
            o.tag = file.tag_before(end);
            p = end;
        }
        o.stop = p;
        Ok(())
    }

    /// Whether the file's records, walked from its first at `head`, reach
    /// `at`: asked where the record that ends there is not the one a slot's
    /// place names, to tell a tear from a file whose records run on by
    /// another history. And what they open to, behind `header`.
    #[cold]
    #[inline(never)]
    pub(crate) fn reaches(
        &self,
        file: &LogStream<'_>,
        head: usize,
        at: usize,
        header: &[u8],
    ) -> Result<(bool, PlainBuf)> {
        let mut plain = PlainBuf::with(header, header.len() + file.len())?;
        let after = self.link.unwrap_or(NO_LINK);
        let stop = self.open_records(file, head, after, &mut plain)?.stop;
        Ok((stop >= at, plain))
    }

    /// Past the record `o` ended at, the first record of this file's
    /// behind it (`record_after`), and along the chain from
    /// there those `take` passes over (`None`), to the first it answers:
    /// where it takes it (`Some(true)`), appended to `plain`, and
    /// `open_records`' walk gone on from its end, `o` extended to where
    /// that ends. Whether one was taken; `o` and `plain` as they were
    /// where none was, or none was found. The bytes between are passed
    /// unread.
    pub(crate) fn open_past(
        &self,
        file: &LogStream<'_>,
        o: &mut Opened,
        spend: &mut dyn FnMut(usize) -> Result<()>,
        plain: &mut PlainBuf,
        mut take: impl FnMut(&[u8]) -> Option<bool>,
    ) -> Result<bool> {
        let at = plain.len();
        let mut found = self.record_after(file, o, spend, plain)?;
        while let Some(end) = found {
            match take(&plain[at..]) {
                Some(true) => {
                    o.ends.push((plain.len(), end as u64));
                    o.last = Some(end - TAG - (plain.len() - at) - RECORD_HEAD);
                    o.stop = end;
                    o.tag = file.tag_before(end);
                    self.open_on_from(file, o, plain)?;
                    return Ok(true);
                }
                Some(false) => break,
                None => {
                    plain.truncate(at);
                    found = self.open_on(file, end, spend, plain)?;
                }
            }
        }
        plain.truncate(at);
        Ok(false)
    }

    /// The record at `p` of a log file's bytes, sealed after `prev`,
    /// decrypted and appended to `plain`, and where it ends in the file;
    /// none, and `plain` as it was, where it is not whole or fails its
    /// check.
    fn open_record(
        &self,
        file: &LogStream<'_>,
        p: usize,
        prev: &Link,
        plain: &mut PlainBuf,
    ) -> Result<Option<usize>> {
        let Some(end) = record_end(file, p) else {
            return Ok(None);
        };
        let body = p + RECORD_HEAD;
        let len = (end - TAG - body) as u32;
        let nonce: [u8; NONCE] = file.get(p + 4);
        let tag: [u8; TAG] = file.get(end - TAG);
        let at = plain.len();
        plain.reserve(end - TAG - body)?;
        file.extend(body, end - TAG, &mut |b| plain.extend_from_slice(b));
        let (aad, n) = self.aad(p as u64, len, prev);
        let holds = pager::caught("decrypted", || {
            Ok(self.aead.decrypt(&nonce, &aad[..n], &mut plain[at..], &tag))
        });
        if !matches!(holds, Ok(true)) {
            plain.truncate(at);
        }
        Ok(holds?.then_some(end))
    }

    /// The first record at `p` or past it, along the chain the lengths
    /// from `p` name, that opens, into `plain`, and where it ends: a record
    /// that fails its tag is passed by its length, unverified, and the one
    /// that opens where the chain lands verifies the chain. None where a
    /// length runs past the file.
    fn open_on(
        &self,
        file: &LogStream<'_>,
        mut p: usize,
        spend: &mut dyn FnMut(usize) -> Result<()>,
        plain: &mut PlainBuf,
    ) -> Result<Option<usize>> {
        while let Some(e) = record_end(file, p) {
            spend(e - p)?;
            if self.open_record(file, p, &NO_LINK, plain)?.is_some() {
                return Ok(Some(e));
            }
            p = e;
        }
        Ok(None)
    }

    /// The first record of this file's behind the one `o` ended at, into
    /// `plain`, and where it ends: the first that opens along the chain of
    /// lengths from the failed record (`open_on`), or, where none does, by
    /// the nonce after its own (`by_nonce`).
    fn record_after(
        &self,
        file: &LogStream<'_>,
        o: &Opened,
        spend: &mut dyn FnMut(usize) -> Result<()>,
        plain: &mut PlainBuf,
    ) -> Result<Option<usize>> {
        let p = o.stop;
        if let Some(failed_end) = record_end(file, p) {
            if let Some(e) = self.open_on(file, failed_end, spend, plain)? {
                return Ok(Some(e));
            }
        }
        self.by_nonce(file, o, spend, plain)
    }

    /// The nearest record past the failed one at `o.stop` that bears a
    /// nonce of the open that wrote it, a count past its, and opens: under
    /// the failed record's own prefix and count -- a record whose length is
    /// what failed, the first an open wrote among them (the second review's
    /// item 11: each open draws a prefix of its own, and the first record
    /// after a reopen was looked past by the prefix of the open before) --
    /// or under the last record that opened's, where the failed record's
    /// nonce is what failed. A prefix of zeroes is a tail no record was
    /// written to, and is not looked for. A record of a last life's under
    /// its own prefix opens under no key of this file's.
    ///
    /// One scan in the file's order, both looks asked at each offset, so
    /// that what it finds depends on the bytes before it alone: a later
    /// life of the file appends from where its open's walk ended, behind
    /// every record that walk took, and its records -- whose counts start
    /// again under a prefix of their own, and meet the looks by count
    /// alone -- never stand ahead of the record an earlier open took
    /// here. Scanned whole under one look and then the other, the first
    /// look found such a record of a later life's ahead of the earlier
    /// open's, refused it as a batch above the floor, and the open cut the
    /// file back to the hole with every commit that life synced (seed
    /// 1000790 of the fuzz's `cipher-rollback`).
    fn by_nonce(
        &self,
        stream: &LogStream<'_>,
        o: &Opened,
        spend: &mut dyn FnMut(usize) -> Result<()>,
        plain: &mut PlainBuf,
    ) -> Result<Option<usize>> {
        let p = o.stop;
        if !o.room_past(stream) {
            return Ok(None);
        }
        // A search of every offset past the failed record, which the walk
        // of a log that ends where its records do never reaches: over the
        // stream whole, copied out where the file is paged.
        let all = stream.all();
        let file: &[u8] = &all;
        let flat = LogStream::whole(file);
        let count =
            |q: usize| u32::from_le_bytes(file[q + 12..q + RECORD_HEAD].try_into().unwrap());
        // Each look: a prefix, the count past which a record under it is
        // the next, and the count that says it alone. The record after the
        // failed one is the next of the open that wrote it: under its
        // prefix and a count past it where an open draws one prefix; where
        // it draws eight bytes a nonce from the kernel's generator
        // (`Nonces`), the count alone says it, the failed record's next,
        // or past the last that opened, the one after the failed record's.
        let failed = &file[p + 4..p + 12];
        let mut looks: Vec<(&[u8], u32, u32)> = Vec::with_capacity(2);
        let mut asked = vec![(0u32, failed, count(p))];
        if let Some(last) = o.last {
            let prefix = &file[last + 4..last + 12];
            if prefix != failed {
                asked.push((1, prefix, count(last)));
            }
        }
        for (i, prefix, after) in asked {
            if !prefix.iter().all(|&b| b == 0) {
                looks.push((prefix, after, after.wrapping_add(1 + i)));
            }
        }
        #[cfg(test)]
        if OLD_LOOK.with(|c| c.get()) {
            return self.by_nonce_whole_each(file, &flat, p, &looks, spend, plain);
        }
        let mut q = p + 1;
        while q + RECORD_HEAD + TAG <= file.len() {
            let c = count(q);
            let nonce = &file[q + 4..q + 12];
            if looks
                .iter()
                .any(|&(prefix, after, next)| c == next || (c > after && nonce == prefix))
            {
                if let Some(e) = record_end(&flat, q) {
                    spend(e - q)?;
                    if self.open_record(&flat, q, &NO_LINK, plain)?.is_some() {
                        #[cfg(test)]
                        LOOK_TOOK.with(|t| t.borrow_mut().push(q));
                        return Ok(Some(e));
                    }
                }
            }
            q += 1;
        }
        Ok(None)
    }

    /// `by_nonce` as it was before its one scan, for a test that makes a
    /// store the way a writer from before it did: the file scanned whole
    /// under each look in turn, the first look's every offset before the
    /// second's first.
    #[cfg(test)]
    fn by_nonce_whole_each(
        &self,
        file: &[u8],
        flat: &LogStream<'_>,
        p: usize,
        looks: &[(&[u8], u32, u32)],
        spend: &mut dyn FnMut(usize) -> Result<()>,
        plain: &mut PlainBuf,
    ) -> Result<Option<usize>> {
        let count =
            |q: usize| u32::from_le_bytes(file[q + 12..q + RECORD_HEAD].try_into().unwrap());
        for &(prefix, after, next) in looks {
            let mut q = p + 1;
            while q + RECORD_HEAD + TAG <= file.len() {
                let c = count(q);
                if c == next || (c > after && &file[q + 4..q + 12] == prefix) {
                    if let Some(e) = record_end(flat, q) {
                        spend(e - q)?;
                        if self.open_record(flat, q, &NO_LINK, plain)?.is_some() {
                            LOOK_TOOK.with(|t| t.borrow_mut().push(q));
                            return Ok(Some(e));
                        }
                    }
                }
                q += 1;
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
thread_local! {
    /// A test's: this thread's walks look past a failed record of a sealed
    /// log as v0.1.0's did (`by_nonce_whole_each`).
    pub(crate) static OLD_LOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A test's: where in its file each record this thread's looks past a
    /// failed one found begins, in the order found.
    pub(crate) static LOOK_TOOK: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Whether a log file is begun as v0.1.0 began one and no place of the
    /// log is noted for a slot: the store such a build leaves, for a test
    /// of what this one makes of it.
    pub(crate) static OLD_FORM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What `open_records` read of a log file: each record's ends in the
/// plaintext and in the file, the place the first that did not open
/// stands at, and where the last that did begins.
#[cfg(feature = "cipher")]
pub(crate) struct Opened {
    pub(crate) ends: Vec<(usize, u64)>,
    pub(crate) stop: usize,
    /// What the record at `stop` would follow: the tag of the last that
    /// opened, or what the first was held to.
    pub(crate) tag: Link,
    last: Option<usize>,
}

#[cfg(feature = "cipher")]
impl Opened {
    /// Whether the stream holds room for a record where the walk stopped:
    /// where it does not, the log ends where its records do, and nothing
    /// stands past them to look for (`LogCipher::open_past`).
    #[cfg(feature = "cipher")]
    pub(crate) fn room_past(&self, file: &LogStream<'_>) -> bool {
        file.len().saturating_sub(self.stop) >= RECORD_HEAD + TAG
    }
}

/// Where the record whose head is at `p` ends by its length, if the file
/// holds that much.
#[cfg(feature = "cipher")]
fn record_end(file: &LogStream<'_>, p: usize) -> Option<usize> {
    if file.len().checked_sub(p)? < RECORD_HEAD + TAG {
        return None;
    }
    let len = u32::from_le_bytes(file.get(p));
    (p + RECORD_HEAD)
        .checked_add(len as usize)
        .and_then(|e| e.checked_add(TAG))
        .filter(|&e| e <= file.len())
}

// ------------------------------------------------------------- the door --

/// A file as the door hands it to the engine: every open and create below
/// answers one, and what the engine does with a file it does through this
/// type's methods, each the standard library's call or the system call the
/// engine made on the descriptor itself before the type stood here
/// (`pwritev`, `sync_file_range`, `posix_fadvise`, a second description by
/// `/proc/self/fd`, `kcmp`). So the engine names no descriptor, and a file
/// that is not a file of the directory's own has one place to be told from
/// one that is: a plain store's file and a memory file of a store under a
/// cipher are the standard library's file under it, and a file of a store
/// kept in one file is an extent of that file (`onefile::ExtFile`), every
/// offset the engine names the file's own.
///
/// The two are told apart by one test a call, of `ext`, and a caller that
/// makes a test of its own before every call -- a segment's writer, whose
/// every write and sync asks one byte first -- carries the answer there
/// and calls the directory's file with no test (`plain`): `os` is at one
/// place in both kinds, and under a file of a data file it is a
/// descriptor of nothing (`nowhere`), which takes no write and syncs
/// nothing, so a call that should have asked fails where it is made, and
/// never writes the data file at an offset that is another file's.
pub(crate) struct File {
    os: OsFile,
    /// Dropped by `File`'s own drop, out of line, where there is one: a
    /// file of the directory's own is closed on one test, and its drop
    /// stays small enough to be written into whoever drops it.
    ext: std::mem::ManuallyDrop<Option<Box<ExtFile>>>,
}

impl Drop for File {
    #[inline]
    fn drop(&mut self) {
        if self.ext.is_some() {
            self.drop_ext();
        }
    }
}

/// Which of the two a file is, as each of its methods asks.
enum Kept<'a> {
    Os(&'a OsFile),
    Ext(&'a ExtFile),
}

/// A descriptor of nothing, read-only on `/dev/null`: what stands at
/// `File::os` under a file of a store's data file. A write through it is
/// refused, a sync of it is an error, a read of it is the end of a file,
/// and an advice or a writeback over it is of no page.
fn nowhere() -> Result<OsFile> {
    static NOWHERE: std::sync::OnceLock<OsFile> = std::sync::OnceLock::new();
    let f = match NOWHERE.get() {
        Some(f) => f,
        None => {
            let f = OsFile::open("/dev/null")?;
            NOWHERE.get_or_init(|| f)
        }
    };
    f.try_clone()
}

/// One `pwritev` of `iov` at `at` on `f`: what the call returned.
#[inline(always)]
fn os_pwritev(f: &OsFile, iov: &[std::io::IoSlice<'_>], at: u64) -> isize {
    use std::os::fd::AsRawFd;
    // SAFETY: `IoSlice` is ABI-compatible with `iovec` on unix, and every
    // slice it names is borrowed for the call.
    unsafe {
        libc::pwritev(
            f.as_raw_fd(),
            iov.as_ptr() as *const libc::iovec,
            iov.len().min(1024) as libc::c_int,
            at as libc::off_t,
        )
    }
}

/// A file as one of the directory's own, with no look at which it is
/// (`File::plain`): the calls a writer makes beside a test of its own.
pub(crate) struct Plain<'a>(&'a OsFile);

impl Plain<'_> {
    /// `File::pwritev`.
    #[inline(always)]
    pub(crate) fn pwritev(&self, iov: &[std::io::IoSlice<'_>], at: u64) -> isize {
        door("writes a file");
        os_pwritev(self.0, iov, at)
    }

    /// `File::write_all_at`.
    #[inline]
    pub(crate) fn write_all_at(&self, buf: &[u8], at: u64) -> Result<()> {
        door("writes a file");
        std::os::unix::fs::FileExt::write_all_at(self.0, buf, at)
            .map_err(|e| said_of(e, "writing", self.0))
    }

    /// `File::sync_data`.
    #[inline]
    pub(crate) fn sync_data(&self) -> Result<()> {
        door_sync(self.0);
        os_sync_data(self.0).map_err(|e| said_of(sync_failed(e), "syncing", self.0))
    }

    /// `sync_data` of the file at `path`, whose first `covers` bytes were
    /// written before it: recorded where the trace is on (`trace_io`,
    /// `note_synced`) once the fdatasync has returned, and only then, so
    /// the record is of calls made, not of a caller's word that it made
    /// one. The length is the caller's, since a file written into room
    /// made ahead of it (`Options::wal_ahead_bytes`) is longer than what
    /// its writer has put in it.
    #[inline]
    pub(crate) fn sync_data_at(&self, path: &Path, covers: u64) -> Result<()> {
        door_sync(self.0);
        os_sync_data(self.0).map_err(|e| said(sync_failed(e), "syncing", path))?;
        if tracing() {
            note_synced(path, covers);
        }
        Ok(())
    }

    /// `File::start_writeback`.
    #[inline]
    pub(crate) fn start_writeback(&self, at: u64, len: u64) {
        #[cfg(all(test, target_os = "linux"))]
        if unsynced(self.0) {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: a writeback over a range of an open file; the call
            // reads and writes no memory of ours.
            let _ = unsafe {
                libc::sync_file_range(
                    self.0.as_raw_fd(),
                    at as libc::off64_t,
                    len as libc::off64_t,
                    libc::SYNC_FILE_RANGE_WRITE,
                )
            };
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (at, len);
    }
}

/// The asks a held drop makes at the most (`File::drop_held`): the first,
/// and two again where the kernel's count after finds pages left.
pub(crate) const DROP_ASKS: u32 = 3;

/// What the page cache holds of a range of a file, by the kernel's count
/// (`File::cache_held`): its pages, and of them those dirty and those under
/// writeback, which a drop (`POSIX_FADV_DONTNEED`) skips.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CacheHeld {
    pub cached: u64,
    pub dirty: u64,
    pub writeback: u64,
}

impl CacheHeld {
    /// The pages a drop skips for their writeback: dirty, or under
    /// writeback, which the kernel counts apart.
    pub(crate) fn busy(&self) -> u64 {
        self.dirty + self.writeback
    }
}

/// What a held drop came to (`File::drop_held`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Dropped {
    /// The drops asked, the first included.
    pub asks: u32,
    /// The pages of the range the page cache held after the last: nonzero
    /// where the bound was met with the range not out, `None` where the
    /// count could not be read.
    pub left: Option<u64>,
}

impl File {
    #[inline]
    fn os(f: OsFile) -> File {
        File {
            os: f,
            ext: std::mem::ManuallyDrop::new(None),
        }
    }

    fn ext(f: ExtFile) -> Result<File> {
        Ok(File {
            os: nowhere()?,
            ext: std::mem::ManuallyDrop::new(Some(Box::new(f))),
        })
    }

    #[cold]
    #[inline(never)]
    fn drop_ext(&mut self) {
        // SAFETY: dropped once, here, from the file's own drop.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.ext) }
    }

    #[inline(always)]
    fn kept(&self) -> Kept<'_> {
        match &*self.ext {
            None => Kept::Os(&self.os),
            Some(x) => Kept::Ext(x),
        }
    }

    /// The file as one of the directory's own, with no look at which it
    /// is: for a caller that has asked (`is_placed`) and carries the
    /// answer on a test it makes anyway. Under a file of a store's data
    /// file this is a descriptor of nothing, and every call on it fails
    /// or does nothing.
    #[inline(always)]
    pub(crate) fn plain(&self) -> Plain<'_> {
        Plain(&self.os)
    }

    /// Whether this is a file of a store's data file, which `plain`'s
    /// calls are not for.
    #[inline]
    pub(crate) fn is_placed(&self) -> bool {
        self.ext.is_some()
    }

    /// A file of a store's data file hands each of its writes to the
    /// device as it lands (`start_writeback` over the bytes written)
    /// where `on`: what a segment's writer does for a file of its own
    /// after each piece, said once here since such a file's writes are
    /// made off the writer's fast path. Nothing for a file of the
    /// directory's own.
    pub(crate) fn hint_writes(&self, on: bool) {
        if let Kept::Ext(x) = self.kept() {
            x.hint_writes(on);
        }
    }

    /// The standard library's file under this one, for the callers that
    /// hand it to something that takes one: a mapping made of it
    /// (`memmap2`). Each is of a file the directory holds under its own
    /// name -- the log, a run of ordered ingest -- and a file of a store's
    /// data file, which has none of its own, is refused: its mapping is
    /// `map`'s.
    #[inline]
    pub(crate) fn as_os(&self) -> Result<&OsFile> {
        match self.kept() {
            Kept::Os(f) => Ok(f),
            Kept::Ext(_) => Err(Error::other(
                "a file of the store's data file has no file of its own",
            )),
        }
    }

    /// The file mapped whole for reading, as `vault::map` maps it by its
    /// path: a mapping of the file under this handle, or of its extent.
    pub(crate) fn map(&self) -> Result<MmapBytes> {
        door("maps a file");
        match self.kept() {
            // SAFETY: the contract `MmapBytes::open` takes -- the file is
            // not cut under the mapping.
            Kept::Os(f) => Ok(MmapBytes::from_map(mapped(unsafe {
                memmap2::Mmap::map(f)
            })?)),
            Kept::Ext(x) => x.map(),
        }
    }

    /// `File::sync_data`.
    #[inline]
    pub(crate) fn sync_data(&self) -> Result<()> {
        match self.kept() {
            Kept::Os(f) => door_sync(f),
            Kept::Ext(_) => door_waits("syncs a file"),
        }
        match self.kept() {
            Kept::Os(f) => os_sync_data(f).map_err(sync_failed),
            Kept::Ext(x) => x.sync().map_err(sync_failed),
        }
        .map_err(|e| self.said(e, "syncing"))
    }

    /// `sync_data` of the file at `path`, recorded as `Plain::sync_data_at`
    /// records it, covering the whole file: one nothing is written to once
    /// it is synced so (a log file a rotation closed).
    #[inline]
    pub(crate) fn sync_data_at(&self, path: &Path) -> Result<()> {
        door("syncs a file");
        let len = tracing().then(|| self.len().ok()).flatten();
        self.sync_data()?;
        if let Some(len) = len {
            note_synced(path, len);
        }
        Ok(())
    }

    /// `File::sync_all`.
    #[inline]
    pub(crate) fn sync_all(&self) -> Result<()> {
        match self.kept() {
            Kept::Os(f) => door_sync(f),
            Kept::Ext(_) => door_waits("syncs a file"),
        }
        match self.kept() {
            Kept::Os(f) => os_sync_all(f).map_err(sync_failed),
            Kept::Ext(x) => x.sync().map_err(sync_failed),
        }
        .map_err(|e| self.said(e, "syncing"))
    }

    /// This file's bytes are all written and it asks for no sync of its
    /// own: for a file a store regenerates, written beside one whose sync
    /// follows. Nothing for a file of its own, which a store finds again by
    /// its name and checks; a file of a store's data file is found only
    /// through a manifest, which names what a sync has covered, so it asks
    /// to be covered by the next sync of any file of the store
    /// (`ExtFile::ride`). Whether it is one (`rides`).
    #[inline]
    pub(crate) fn ride(&self) -> bool {
        if let Kept::Ext(x) = self.kept() {
            x.ride();
        }
        self.rides()
    }

    /// Whether this is a file of a store's data file, which a sync of any
    /// other of the store's covers once it is all written (`ride`).
    #[inline]
    pub(crate) fn rides(&self) -> bool {
        matches!(self.kept(), Kept::Ext(_))
    }

    /// `File::set_len`.
    #[inline]
    pub(crate) fn set_len(&self, len: u64) -> Result<()> {
        door("cuts a file");
        match self.kept() {
            Kept::Os(f) => f.set_len(len),
            Kept::Ext(x) => x.set_len(len),
        }
        .map_err(|e| self.said(e, "setting the length of"))
    }

    /// The names the file has in its filesystem; none for a file of a
    /// store's data file, whose table holds it.
    pub(crate) fn links(&self) -> Result<Option<u64>> {
        use std::os::unix::fs::MetadataExt;
        match self.kept() {
            Kept::Os(f) => Ok(Some(f.metadata()?.nlink())),
            Kept::Ext(_) => Ok(None),
        }
    }

    /// The file's length: `File::metadata`'s.
    #[inline]
    pub(crate) fn len(&self) -> Result<u64> {
        match self.kept() {
            Kept::Os(f) => Ok(f.metadata()?.len()),
            Kept::Ext(x) => Ok(x.len()),
        }
    }

    /// `File::try_clone`: a second handle on the same open file
    /// description, its position shared.
    #[inline]
    pub(crate) fn try_clone(&self) -> Result<File> {
        match self.kept() {
            Kept::Os(f) => f.try_clone().map(File::os),
            Kept::Ext(x) => x.try_clone().and_then(File::ext),
        }
    }

    /// `FileExt::read_exact_at`.
    #[inline]
    pub(crate) fn read_exact_at(&self, buf: &mut [u8], at: u64) -> Result<()> {
        match self.kept() {
            Kept::Os(f) => std::os::unix::fs::FileExt::read_exact_at(f, buf, at),
            Kept::Ext(x) => x.read_exact_at(buf, at),
        }
        .map_err(|e| self.said(e, "reading"))
    }

    /// `FileExt::write_all_at`.
    #[inline]
    pub(crate) fn write_all_at(&self, buf: &[u8], at: u64) -> Result<()> {
        door("writes a file");
        match self.kept() {
            Kept::Os(f) => std::os::unix::fs::FileExt::write_all_at(f, buf, at),
            Kept::Ext(x) => x.write_all_at(buf, at),
        }
        .map_err(|e| self.said(e, "writing"))
    }

    /// One `pwritev` of `iov` at `at`: what the call returned, the bytes
    /// written or a negative with the error in `errno`. The loop over a
    /// short count is the caller's (`db::pwritev_loop`).
    #[inline(always)]
    pub(crate) fn pwritev(&self, iov: &[std::io::IoSlice<'_>], at: u64) -> isize {
        door("writes a file");
        match self.kept() {
            Kept::Os(f) => os_pwritev(f, iov, at),
            Kept::Ext(x) => x.pwritev(iov, at),
        }
    }

    /// `e`, the answer of a call on this file, with what was being done and
    /// the file's path (`said`): of a file of a store's data file, the data
    /// file's.
    #[cold]
    #[inline(never)]
    pub(crate) fn said(&self, e: Error, doing: &str) -> Error {
        match self.kept() {
            Kept::Os(f) => said_of(e, doing, f),
            Kept::Ext(x) => said_of(e, doing, x.description()),
        }
    }

    /// The descriptor a call on this file is made through and the range
    /// `[at, at + len)` of the file as that descriptor has it: the file's
    /// own and the range as given, a length of nothing reaching the file's
    /// end; or the data file's and the range within the file's extent, a
    /// length of nothing being the extent's and never the data file's.
    /// `None` where the range is nothing of the file's.
    #[cfg(target_os = "linux")]
    #[inline]
    fn fd_range(&self, at: u64, len: u64) -> Option<(libc::c_int, u64, u64)> {
        use std::os::fd::AsRawFd;
        match self.kept() {
            Kept::Os(f) => Some((f.as_raw_fd(), at, len)),
            Kept::Ext(x) => {
                let (at, len) = x.range(at, len);
                (len != 0).then(|| (x.description().as_raw_fd(), at, len))
            }
        }
    }

    /// The pages of `len` bytes at `at` handed to the device, waiting for none
    /// to be written: `sync_file_range` with the write flag on Linux, where it
    /// is a hint the later fsync is shorter for; nothing on another
    /// platform, and nothing on an error, since the fsync that follows
    /// writes whatever this did not. A device with much to write already
    /// makes the caller wait for room in its queue.
    #[inline]
    pub(crate) fn start_writeback(&self, at: u64, len: u64) {
        #[cfg(target_os = "linux")]
        let _ = self.sync_range(at, len, libc::SYNC_FILE_RANGE_WRITE);
        #[cfg(not(target_os = "linux"))]
        let _ = (at, len);
    }

    /// `sync_file_range` over `len` bytes at `at` with `flags`, a length
    /// of nothing reaching the file's end: what the call returned. Linux's
    /// alone.
    #[cfg(target_os = "linux")]
    #[inline]
    pub(crate) fn sync_range(&self, at: u64, len: u64, flags: libc::c_uint) -> libc::c_int {
        door("syncs a file");
        #[cfg(test)]
        if matches!(self.kept(), Kept::Os(f) if unsynced(f)) {
            return 0;
        }
        let Some((fd, at, len)) = self.fd_range(at, len) else {
            return 0;
        };
        // SAFETY: a writeback over a range of an open file; the call
        // reads and writes no memory of ours.
        unsafe { libc::sync_file_range(fd, at as libc::off64_t, len as libc::off64_t, flags) }
    }

    /// `posix_fadvise` over `len` bytes at `at`, a length of nothing
    /// reaching the file's end: what the call returned, an error's number
    /// and not `errno`. Linux's alone.
    #[cfg(target_os = "linux")]
    #[inline]
    pub(crate) fn advise(&self, at: u64, len: u64, advice: libc::c_int) -> libc::c_int {
        let Some((fd, at, len)) = self.fd_range(at, len) else {
            return 0;
        };
        let (Ok(at), Ok(len)) = (libc::off_t::try_from(at), libc::off_t::try_from(len)) else {
            return libc::EINVAL;
        };
        // SAFETY: an advice over a range of an open file; nothing is
        // written.
        unsafe { libc::posix_fadvise(fd, at, len, advice) }
    }

    /// `POSIX_FADV_DONTNEED` over `len` bytes at `at`, a length of nothing
    /// reaching the file's end: the clean pages of that range dropped from
    /// the page cache, a mapped page skipped, which is why
    /// `Bytes::advise_dontneed_range` goes first, and a dirty one written
    /// back first and dropped by a later reclaim. Nothing off Linux.
    #[inline]
    pub(crate) fn drop_range(&self, at: u64, len: u64) {
        #[cfg(target_os = "linux")]
        let _ = self.advise(at, len, libc::POSIX_FADV_DONTNEED);
        #[cfg(not(target_os = "linux"))]
        let _ = (at, len);
    }

    /// `POSIX_FADV_RANDOM` over the whole file: a read through this open
    /// takes from the device the pages it asks for and none ahead of them.
    /// Nothing off Linux.
    #[inline]
    pub(crate) fn read_none_ahead(&self) {
        #[cfg(target_os = "linux")]
        let _ = self.advise(0, 0, libc::POSIX_FADV_RANDOM);
    }

    /// `drop_range` over the whole file.
    #[inline]
    pub(crate) fn drop_all(&self) {
        self.drop_range(0, 0)
    }

    /// `[at, at + len)` written back, dropped and held to the kernel's
    /// count after, a length of nothing reaching the file's end: the
    /// writeback waited for and its error answered (`written_back`), the
    /// clean pages dropped (`drop_range`), and the pages the page cache
    /// holds of the range then read (`mincore`, `cached_pages`). A drop is
    /// advice: it skips a page dirty, under writeback, locked by a read in
    /// flight or mapped, and says nothing. Where the count finds pages the
    /// three steps are made again, the writeback's wait first, which
    /// waits out a writeback in flight, `DROP_ASKS` times in all.
    /// `Dropped::left` is the last count, nonzero where the bound was met
    /// with the range not out, which the caller counts; `None` where the
    /// count could not be read, which is no count of none.
    ///
    /// `skip` is a test's seam (`ZInject::skip_drops`): a drop it answers
    /// `true` for is not asked, as a drop that takes nothing leaves the
    /// range.
    pub(crate) fn drop_held(&self, at: u64, len: u64, skip: &dyn Fn() -> bool) -> Result<Dropped> {
        let mut d = Dropped::default();
        for ask in 1..=DROP_ASKS {
            self.written_back(at, len)?;
            if !skip() {
                self.drop_range(at, len);
            }
            d.asks = ask;
            d.left = self.cached_pages(at, len);
            if !matches!(d.left, Some(n) if n > 0) {
                break;
            }
        }
        Ok(d)
    }

    /// `drop_held` for a range whose bytes no one is to read, clean pages of
    /// it asked for first and the rest written back. The writeback's error
    /// is of those bytes, and leaves their pages clean; or, where the
    /// filesystem writes back no range and the whole file is synced, it may
    /// be of a file whose writer opened the data file before it wrote, as
    /// each does (`ExtFile::over`), and is told it by its own sync, since
    /// this one was made through another description. The pages the
    /// cache holds after, a byte a page as `pages_cached` has them, and none
    /// where the filesystem has no device behind its cache (`in_memory`);
    /// `None` where they could not be counted. And whether a writeback
    /// answered an error.
    #[cfg(target_os = "linux")]
    pub(crate) fn let_go(&self, at: u64, len: u64) -> (Option<Vec<u8>>, bool) {
        door_waits("looks at the room a file left");
        let (mut pages, mut failed) = (None, false);
        for ask in 0..=DROP_ASKS {
            if ask > 0 {
                failed |= self.written_back(at, len).is_err();
            }
            self.drop_range(at, len);
            pages = self.pages_cached(at, len);
            if pages.as_ref().is_some_and(|p| p.iter().all(|b| b & 1 == 0)) {
                break;
            }
            if self.in_memory() {
                return (Some(Vec::new()), failed);
            }
        }
        (pages, failed)
    }

    /// The pages of `[at, at + len)` the page cache holds, a length of
    /// nothing reaching the file's end: `mincore` over a shared mapping of
    /// the range's pages that gives no access, which faults nothing in and is
    /// unmapped before the count returns, so the kernel's answer and not the
    /// store's record of what it asked. No access, since valgrind reads the
    /// head of every file mapped to be read, looking for a program's tables,
    /// and those pages would then be found held behind each drop of an open
    /// it counts (scripts/cost-red.sh, D). `None` where the count cannot be
    /// made, and off Linux.
    #[inline(never)]
    pub(crate) fn cached_pages(&self, at: u64, len: u64) -> Option<u64> {
        let pages = self.pages_cached(at, len)?;
        Some(pages.iter().filter(|b| **b & 1 != 0).count() as u64)
    }

    /// `mincore`'s answer for each page of the range `cached_pages` counts:
    /// the low bit set where the page cache holds it.
    #[inline(always)]
    fn pages_cached(&self, at: u64, len: u64) -> Option<Vec<u8>> {
        #[cfg(target_os = "linux")]
        {
            let (fd, at, len) = self.fd_range(at, len)?;
            let len = if len == 0 {
                self.len().ok()?.checked_sub(at)?
            } else {
                len
            };
            if len == 0 {
                return Some(Vec::new());
            }
            // SAFETY: `sysconf` reads a constant of the system.
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            let page = u64::try_from(page).ok().filter(|p| p.is_power_of_two())?;
            let first = at & !(page - 1);
            let span = usize::try_from((at + len).next_multiple_of(page) - first).ok()?;
            let off = libc::off_t::try_from(first).ok()?;
            // SAFETY: a shared mapping of pages of an open file, which nothing
            // can be read through, and unmapped below before the function
            // returns.
            let base = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    span,
                    libc::PROT_NONE,
                    libc::MAP_SHARED,
                    fd,
                    off,
                )
            };
            if base == libc::MAP_FAILED {
                return None;
            }
            let mut vec = vec![0u8; span / page as usize];
            // SAFETY: the mapping just made, whole, and a byte for each of
            // its pages.
            let rc = unsafe { libc::mincore(base, span, vec.as_mut_ptr().cast()) };
            // SAFETY: the mapping made above, of `span` bytes, which
            // nothing else holds.
            unsafe { libc::munmap(base, span) };
            (rc == 0).then_some(vec)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (at, len);
            None
        }
    }

    /// What the page cache holds of `[at, at + len)`, a length of nothing
    /// reaching the file's end, and why a drop would leave it
    /// (`CacheHeld`): Linux's `cachestat` (syscall 451, the number every
    /// architecture shares, from 6.5), which reads the cache's own marks
    /// and maps nothing: a memory file's pages (a store's under a cipher)
    /// it counts neither dirty nor under writeback. `None` where the kernel
    /// has no such call, and off Linux.
    pub(crate) fn cache_held(&self, at: u64, len: u64) -> Option<CacheHeld> {
        #[cfg(target_os = "linux")]
        {
            let (fd, at, len) = self.fd_range(at, len)?;
            #[repr(C)]
            struct Range {
                off: u64,
                len: u64,
            }
            #[repr(C)]
            #[derive(Default)]
            struct Stat {
                cache: u64,
                dirty: u64,
                writeback: u64,
                evicted: u64,
                recently_evicted: u64,
            }
            const SYS_CACHESTAT: libc::c_long = 451;
            let range = Range { off: at, len };
            let mut st = Stat::default();
            // SAFETY: the call reads `range` and writes `st`, both live
            // here and of the kernel's layout, over an open descriptor.
            let rc = unsafe {
                libc::syscall(
                    SYS_CACHESTAT,
                    fd,
                    &range as *const Range,
                    &mut st as *mut Stat,
                    0 as libc::c_uint,
                )
            };
            let _ = (st.evicted, st.recently_evicted);
            (rc == 0).then_some(CacheHeld {
                cached: st.cache,
                dirty: st.dirty,
                writeback: st.writeback,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (at, len);
            None
        }
    }

    /// `POSIX_FADV_WILLNEED` over `len` bytes at `at`: the reads started
    /// and none waited for, a page the cache holds already not read again.
    /// Linux's alone, as its one caller is (`zfile::ask_file`).
    #[cfg(target_os = "linux")]
    #[inline]
    pub(crate) fn ask_range(&self, at: u64, len: u64) {
        let _ = self.advise(at, len, libc::POSIX_FADV_WILLNEED);
    }

    /// `[at, at + len)` written back and waited for, a length of nothing
    /// reaching the file's end, and the writeback's error read: by
    /// `sync_file_range` with both waits, which reports a writeback error
    /// the descriptor has not yet seen as an fsync does, once, and asks
    /// the filesystem for no journal commit and the device for no flush,
    /// as an fsync would. By the file's sync where that call's answer says
    /// nothing of the bytes: off Linux, on a filesystem not known to write
    /// the range (`ranges_reach_the_device`), and where the system has no
    /// such call or refuses it. The answer is whether it was the range
    /// alone, and not all of the file by its sync.
    pub(crate) fn written_back(&self, at: u64, len: u64) -> Result<bool> {
        #[cfg(target_os = "linux")]
        if self.ranges_reach_the_device() {
            let rc = self.sync_range(
                at,
                len,
                libc::SYNC_FILE_RANGE_WAIT_BEFORE
                    | libc::SYNC_FILE_RANGE_WRITE
                    | libc::SYNC_FILE_RANGE_WAIT_AFTER,
            );
            if rc == 0 {
                return Ok(true);
            }
            let e = Error::last_os_error();
            if !not_here(&e) {
                return Err(self.said(sync_failed(e), "syncing"));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (at, len);
        self.sync_data().map(|()| false)
    }

    /// Whether a waited `sync_file_range` of this file writes its pages:
    /// on ext2, ext3, ext4, xfs and tmpfs. On overlayfs it answers `0` and
    /// writes nothing, the pages being another inode's, so a filesystem is
    /// named here once it is known to, and any other's files are synced.
    #[cfg(target_os = "linux")]
    fn ranges_reach_the_device(&self) -> bool {
        let Some((fd, ..)) = self.fd_range(0, 0) else {
            return false;
        };
        // SAFETY: plain integers, for which zeroes are a value.
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: an open file, and a struct of the call's own to fill.
        if unsafe { libc::fstatfs(fd, &mut st) } != 0 {
            return false;
        }
        const EXT: u32 = 0xef53;
        const XFS: u32 = 0x5846_5342;
        const TMPFS: u32 = 0x0102_1994;
        matches!(st.f_type as u32, EXT | XFS | TMPFS)
    }

    /// Another open file description of the same file, for a thread that
    /// syncs it beside this one's holder and has to be told of a failure
    /// of its own (`db::HelperShared`): through `/proc/self/fd/<fd>` on
    /// Linux, a path built on the stack; a duplicate of the descriptor
    /// elsewhere. Of a file of a store's data file, another open of the
    /// data file. For reading and syncs, or to `write` it as well.
    pub(crate) fn reopen(&self, write: bool) -> Result<File> {
        let f = match self.kept() {
            Kept::Os(f) => f,
            Kept::Ext(x) => return x.reopen().and_then(File::ext),
        };
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::{AsRawFd, FromRawFd};
            let mut path = *b"/proc/self/fd/\0\0\0\0\0\0\0\0\0\0\0\0";
            let mut digits = [0u8; 10];
            let (mut fd, mut n) = (f.as_raw_fd() as u32, 0);
            loop {
                digits[n] = b'0' + (fd % 10) as u8;
                n += 1;
                fd /= 10;
                if fd == 0 {
                    break;
                }
            }
            for i in 0..n {
                path[14 + i] = digits[n - 1 - i];
            }
            let how = if write { libc::O_RDWR } else { libc::O_RDONLY };
            let fd = loop {
                // SAFETY: `path` is a NUL-terminated string on the stack; the
                // descriptor returned is ours alone.
                let fd = unsafe {
                    libc::open(path.as_ptr() as *const libc::c_char, how | libc::O_CLOEXEC)
                };
                if fd >= 0 {
                    break fd;
                }
                let e = Error::last_os_error();
                if e.kind() != ErrorKind::Interrupted {
                    return Err(e);
                }
            };
            // SAFETY: a descriptor just opened, owned by nothing else.
            Ok(File::os(unsafe { OsFile::from_raw_fd(fd) }))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = write;
            f.try_clone().map(File::os)
        }
    }

    /// The descriptor the file's calls are made through, its number.
    #[cfg(feature = "testing")]
    #[inline]
    fn raw(&self) -> libc::c_int {
        use std::os::fd::AsRawFd;
        match self.kept() {
            Kept::Os(f) => f.as_raw_fd(),
            Kept::Ext(x) => x.description().as_raw_fd(),
        }
    }

    /// Whether this and `other` are one open file description (`kcmp`'s
    /// `KCMP_FILE`): a test's writeback error (`HelperFault`).
    #[cfg(feature = "testing")]
    pub(crate) fn same_description(&self, other: &File) -> bool {
        #[cfg(target_os = "linux")]
        {
            const KCMP_FILE: libc::c_int = 0;
            let pid = std::process::id() as libc::pid_t;
            // SAFETY: compares two of this process's descriptors; no
            // memory.
            let r = unsafe {
                libc::syscall(
                    libc::SYS_kcmp,
                    pid,
                    pid,
                    KCMP_FILE,
                    self.raw() as libc::c_ulong,
                    other.raw() as libc::c_ulong,
                )
            };
            assert!(r >= 0, "kcmp: {}", Error::last_os_error());
            r == 0
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.raw() == other.raw()
        }
    }

    /// Whether the file is on a filesystem that keeps it in memory and
    /// writes it to no device: Linux's tmpfs and ramfs.
    fn in_memory(&self) -> bool {
        const TMPFS_MAGIC: i64 = 0x0102_1994;
        const RAMFS_MAGIC: i64 = 0x8584_58f6;
        self.filesystem()
            .is_some_and(|k| [TMPFS_MAGIC, RAMFS_MAGIC].contains(&k))
    }

    /// The kind of filesystem the file is on, by the kernel's number for it
    /// (`fstatfs`). None off Linux.
    fn filesystem(&self) -> Option<i64> {
        #[cfg(target_os = "linux")]
        #[allow(clippy::unnecessary_cast)] // its width is the architecture's
        return self.stands_on().map(|s| s.f_type as i64);
        #[cfg(not(target_os = "linux"))]
        None
    }

    /// The bytes free on the filesystem the file is on, those it keeps for
    /// root among them. None of one that counts no blocks, and off Linux.
    fn bytes_free(&self) -> Option<u64> {
        #[cfg(target_os = "linux")]
        #[allow(clippy::unnecessary_cast)] // their width is the architecture's
        return self.stands_on().filter(|s| s.f_blocks != 0).map(|s| {
            // What its blocks are counted in, where it says.
            let unit = match s.f_frsize as u64 {
                0 => s.f_bsize as u64,
                n => n,
            };
            (s.f_bfree as u64).saturating_mul(unit)
        });
        #[cfg(not(target_os = "linux"))]
        None
    }

    /// What the kernel says of the filesystem the file is on (`fstatfs`).
    #[cfg(target_os = "linux")]
    #[cold]
    #[inline(never)]
    fn stands_on(&self) -> Option<libc::statfs> {
        let (fd, ..) = self.fd_range(0, 0)?;
        // SAFETY: the call writes `st`, plain old data of the kernel's
        // layout, over an open descriptor.
        unsafe {
            let mut st: libc::statfs = std::mem::zeroed();
            (libc::fstatfs(fd, &raw mut st) == 0).then_some(st)
        }
    }

    /// Whether the file is on an overlay whose own layer is memory, as a
    /// container's may be, which says neither: a file with no name is made
    /// in `dir`, the file's directory, a page of it written and synced, and
    /// its pages asked back. Nothing else holds that file, so a page of it
    /// that stays, the ask having been taken, is memory's.
    #[cold]
    #[inline(never)]
    pub(crate) fn over_memory(&self, dir: &Path) -> bool {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            const OVERLAYFS_MAGIC: i64 = 0x794c_7630;
            if self.filesystem() != Some(OVERLAYFS_MAGIC) {
                return false;
            }
            let asked = || -> Result<Option<u64>> {
                // Not `store_open`, which gives each open flags of its own.
                let f = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .custom_flags(libc::O_TMPFILE)
                    .open(dir)
                    .map(File::os)?;
                f.write_all_at(&[1; 4096], 0)?;
                f.sync_all()?;
                let taken = f.advise(0, 0, libc::POSIX_FADV_DONTNEED) == 0;
                Ok(f.cached_pages(0, 0).filter(|_| taken))
            };
            matches!(asked(), Ok(Some(n)) if n > 0)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = dir;
            false
        }
    }

    /// The filesystem's block, the least of a file it writes at once; a
    /// page where it does not say.
    fn block(&self) -> u64 {
        use std::os::unix::fs::MetadataExt;
        match self.kept() {
            Kept::Os(f) => f.metadata().map_or(4096, |m| m.blksize()),
            _ => 4096,
        }
    }

    /// The file's inode number, for a test's seam that names which file a
    /// failure was made for; for a file of a store's data file, a number
    /// as much its own.
    pub(crate) fn ino(&self) -> Result<u64> {
        use std::os::unix::fs::MetadataExt;
        match self.kept() {
            Kept::Os(f) => Ok(f.metadata()?.ino()),
            Kept::Ext(x) => Ok(x.id()),
        }
    }

    /// `File::try_lock`: an exclusive `flock`, taken or refused at once. A
    /// store's `LOCK` alone (`open_lock`).
    #[inline]
    pub(crate) fn try_lock(&self) -> std::result::Result<(), std::fs::TryLockError> {
        match self.kept() {
            Kept::Os(f) => f.try_lock(),
            Kept::Ext(_) => Err(std::fs::TryLockError::Error(Error::other(
                "a lock on a file of the store's data file",
            ))),
        }
    }

    /// `File::unlock`.
    #[inline]
    pub(crate) fn unlock(&self) -> Result<()> {
        match self.kept() {
            Kept::Os(f) => f.unlock(),
            Kept::Ext(_) => Ok(()),
        }
    }
}

/// `Read::read_to_end` over a file of a store's data file: the rest of it,
/// read in one piece, its length known.
fn ext_to_end(x: &ExtFile, buf: &mut Vec<u8>) -> Result<usize> {
    let at = x.seek(std::io::SeekFrom::Current(0))?;
    let n = x.len().saturating_sub(at) as usize;
    let had = buf.len();
    buf.resize(had + n, 0);
    x.read_exact_at(&mut buf[had..], at)?;
    x.seek(std::io::SeekFrom::Start(at + n as u64))?;
    Ok(n)
}

// The standard library's file answers `read_to_end` and its kin with the
// file's length in hand, where a default built on `read` grows a buffer by
// guesses: each is handed on as it is, so a read through the door makes
// the calls a read of the file made.
impl Read for &File {
    #[inline]
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        match self.kept() {
            Kept::Os(f) => (&*f).read(buf),
            Kept::Ext(x) => x.read(buf),
        }
        .map_err(|e| self.said(e, "reading"))
    }

    #[inline]
    fn read_vectored(&mut self, bufs: &mut [std::io::IoSliceMut<'_>]) -> Result<usize> {
        match self.kept() {
            Kept::Os(f) => (&*f).read_vectored(bufs),
            Kept::Ext(x) => match bufs.iter_mut().find(|b| !b.is_empty()) {
                Some(b) => x.read(b),
                None => Ok(0),
            },
        }
    }

    #[inline]
    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> Result<usize> {
        match self.kept() {
            Kept::Os(f) => (&*f).read_to_end(buf),
            Kept::Ext(x) => ext_to_end(x, buf),
        }
        .map_err(|e| self.said(e, "reading"))
    }

    #[inline]
    fn read_to_string(&mut self, buf: &mut String) -> Result<usize> {
        match self.kept() {
            Kept::Os(f) => (&*f).read_to_string(buf),
            Kept::Ext(x) => {
                let mut bytes = Vec::new();
                let n = ext_to_end(x, &mut bytes)?;
                buf.push_str(
                    std::str::from_utf8(&bytes)
                        .map_err(|_| Error::new(ErrorKind::InvalidData, "not UTF-8"))?,
                );
                Ok(n)
            }
        }
    }
}

impl Read for File {
    #[inline]
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        (&*self).read(buf)
    }

    #[inline]
    fn read_vectored(&mut self, bufs: &mut [std::io::IoSliceMut<'_>]) -> Result<usize> {
        (&*self).read_vectored(bufs)
    }

    #[inline]
    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> Result<usize> {
        (&*self).read_to_end(buf)
    }

    #[inline]
    fn read_to_string(&mut self, buf: &mut String) -> Result<usize> {
        (&*self).read_to_string(buf)
    }

    #[inline]
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {
        match self.kept() {
            Kept::Os(f) => {
                let mut f = f;
                f.read_exact(buf).map_err(|e| self.said(e, "reading"))
            }
            Kept::Ext(x) => {
                let mut rest = buf;
                while !rest.is_empty() {
                    match x.read(rest)? {
                        0 => {
                            return Err(Error::new(
                                ErrorKind::UnexpectedEof,
                                "failed to fill whole buffer",
                            ))
                        }
                        n => rest = &mut rest[n..],
                    }
                }
                Ok(())
            }
        }
    }
}

impl Write for &File {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        match self.kept() {
            Kept::Os(f) => (&*f).write(buf),
            Kept::Ext(x) => x.write(buf),
        }
        .map_err(|e| self.said(e, "writing"))
    }

    #[inline]
    fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> Result<usize> {
        match self.kept() {
            Kept::Os(f) => (&*f).write_vectored(bufs),
            Kept::Ext(x) => match bufs.iter().find(|b| !b.is_empty()) {
                Some(b) => x.write(b),
                None => Ok(0),
            },
        }
    }

    #[inline]
    fn flush(&mut self) -> Result<()> {
        match self.kept() {
            Kept::Os(f) => (&*f).flush(),
            Kept::Ext(_) => Ok(()),
        }
    }
}

impl Write for File {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        (&*self).write(buf)
    }

    #[inline]
    fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> Result<usize> {
        (&*self).write_vectored(bufs)
    }

    #[inline]
    fn write_all(&mut self, buf: &[u8]) -> Result<()> {
        match self.kept() {
            Kept::Os(f) => {
                let mut f = f;
                f.write_all(buf).map_err(|e| self.said(e, "writing"))
            }
            Kept::Ext(_) => {
                let mut rest = buf;
                while !rest.is_empty() {
                    let n = (&*self).write(rest)?;
                    rest = &rest[n..];
                }
                Ok(())
            }
        }
    }

    #[inline]
    fn flush(&mut self) -> Result<()> {
        (&*self).flush()
    }
}

impl std::io::Seek for &File {
    #[inline]
    fn seek(&mut self, pos: std::io::SeekFrom) -> Result<u64> {
        match self.kept() {
            Kept::Os(f) => (&*f).seek(pos),
            Kept::Ext(x) => x.seek(pos),
        }
    }
}

impl std::io::Seek for File {
    #[inline]
    fn seek(&mut self, pos: std::io::SeekFrom) -> Result<u64> {
        (&*self).seek(pos)
    }
}

impl std::fmt::Debug for File {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kept() {
            Kept::Os(o) => o.fmt(f),
            Kept::Ext(x) => write!(f, "File(extent {:#x})", x.id()),
        }
    }
}

/// What a thread of a store's says of itself to the door (`counted`): for
/// as long as it lives, the thread is one `Db::crash` waits for, or is
/// covered by one that is, and why.
pub(crate) struct Counted(());

#[cfg(debug_assertions)]
thread_local! {
    static COUNTED: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// This thread said to be one a crash waits for, or covered by one, for
/// the guard's life: by a counted thread at its start (`db::LifeJob`), and
/// by one whose owner is waited for, with what covers it. Nothing in a
/// build without debug assertions.
pub(crate) fn counted(why: &'static str) -> Counted {
    #[cfg(debug_assertions)]
    COUNTED.with(|c| c.set(Some(why)));
    #[cfg(not(debug_assertions))]
    let _ = why;
    Counted(())
}

#[cfg(debug_assertions)]
impl Drop for Counted {
    fn drop(&mut self) {
        COUNTED.with(|c| c.set(None));
    }
}

/// The door's question of the thread at it, under debug assertions alone:
/// a thread the store made (its name begins `supdb-`) that opens, maps,
/// writes, syncs or renames a file is one a crash waits for or is covered
/// by one, and has said so (`counted`). `Db::crash` returns only once
/// nothing of the store runs, and it knows a thread by its count alone: a
/// thread that touched a file with no count ran on past a crash's return,
/// over a directory whoever opened the store next took for its own, and
/// no test said so. The caller's threads have other names and are no
/// business of the count. The cache's two opens of an envelope ask too
/// (`pager::Back::open`, its drop of a file's cached pages), which reach
/// the kernel past every function here.
#[inline(always)]
pub(super) fn door(_what: &'static str) {
    #[cfg(debug_assertions)]
    door_asked(_what);
}

/// `door` at a wait on the device, for which the store's own thread holds
/// nothing (`pager::holds_nothing`).
#[inline(always)]
pub(crate) fn door_waits(what: &'static str) {
    door(what);
    super::pager::holds_nothing(what);
}

/// `File::sync_data`, past the door.
#[inline(always)]
fn os_sync_data(f: &OsFile) -> Result<()> {
    #[cfg(all(test, target_os = "linux"))]
    if unsynced(f) {
        return Ok(());
    }
    f.sync_data()
}

/// `File::sync_all`, past the door.
#[inline(always)]
fn os_sync_all(f: &OsFile) -> Result<()> {
    #[cfg(all(test, target_os = "linux"))]
    if unsynced(f) {
        return Ok(());
    }
    f.sync_all()
}

/// The directories whose files and names no test looks for on the device
/// (`leave_unsynced`).
#[cfg(all(test, target_os = "linux"))]
static UNSYNCED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
#[cfg(all(test, target_os = "linux"))]
static UNSYNCED_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A test's, of the store it is to make in `dir`: every sync there answers
/// `Ok` and asks the device for nothing. For a test that counts what a read
/// or a merge does, over a store of many small files; never for one of what
/// a crash leaves.
#[cfg(test)]
pub(crate) fn leave_unsynced(dir: &Path) {
    #[cfg(target_os = "linux")]
    {
        lock(&UNSYNCED).push(dir.to_path_buf());
        UNSYNCED_ANY.store(true, Ordering::Release);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = dir;
}

#[cfg(all(test, target_os = "linux"))]
fn unsynced(f: &OsFile) -> bool {
    UNSYNCED_ANY.load(Ordering::Acquire)
        && path_of(f).is_some_and(|p| lock(&UNSYNCED).iter().any(|d| p.starts_with(d)))
}

/// `door` before `_f` is synced: a wait on the device where the file has a
/// name. One that has none is a memory file, whose sync waits for nothing.
#[inline(always)]
fn door_sync(_f: &OsFile) {
    door("syncs a file");
    #[cfg(debug_assertions)]
    if _f
        .metadata()
        .is_ok_and(|m| std::os::unix::fs::MetadataExt::nlink(&m) > 0)
    {
        super::pager::holds_nothing("syncs a file");
    }
}

#[cfg(debug_assertions)]
fn door_asked(what: &'static str) {
    if COUNTED.with(|c| c.get()).is_some() {
        return;
    }
    let t = std::thread::current();
    let name = crate::bytes::thread_name().or(t.name());
    if let Some(name) = name.filter(|n| n.starts_with("supdb-")) {
        panic!(
            "the thread {name} is a store's and {what} with no count a crash waits for \
             (`Life`) and no word of what covers it (`vault::counted`)"
        );
    }
}

/// A file of the directory's own, for reading (`store_open`).
fn open_plain(path: &Path) -> Result<OsFile> {
    store_open(OpenOptions::new().read(true), path).map_err(|e| said_at(e, "opening", path))
}

/// A file of the directory's own made, or cut to nothing, and open for
/// writing (`store_open`).
fn create_plain(path: &Path) -> Result<OsFile> {
    store_open(
        OpenOptions::new().write(true).create(true).truncate(true),
        path,
    )
    .map_err(|e| said_at(e, "making", path))
}

/// The bytes of a file of the directory's own (`store_open`).
fn read_plain(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_plain(path)?
        .read_to_end(&mut bytes)
        .map_err(|e| said_at(e, "reading", path))?;
    Ok(bytes)
}

/// `File::create`: the file made, or cut to nothing, and open for writing.
pub(crate) fn create(path: impl AsRef<Path>) -> Result<File> {
    let path = path.as_ref();
    named(create_at(path), "making", path)
}

#[inline(always)]
fn create_at(path: &Path) -> Result<File> {
    door("creates a file");
    let f = match behind(path) {
        Behind::Fitted(p) => return create(p),
        Behind::Plain => create_plain(path),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => create_plain(&v.real().join(name)),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => v.make(&name),
        Behind::One(o, name) if onefile::takes(&name) => return o.make(&name).and_then(File::ext),
        Behind::One(..) => create_plain(path),
    };
    f.map(File::os)
}

/// The file at `path`, just made, is to hold `bytes`: said to the store's
/// cache where the store is under a cipher, which gives way ahead of a
/// file it would otherwise learn of a page at a time (`Coming`). Nothing
/// for a plain store, whose files are the page cache's.
pub(crate) fn expect(path: impl AsRef<Path>, bytes: u64) {
    let path = path.as_ref();
    match behind(path) {
        Behind::Fitted(_) => {}
        Behind::Plain => {}
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => {
            if !passes(&name) {
                v.expect(&name, bytes);
            }
        }
        Behind::One(o, name) => o.expect(&name, bytes),
    }
}

/// `create`, readable as well: what a writer that reads its own bytes back
/// opens. Under the name it is given, however long (`behind_given`): a
/// segment writer's path is its caller's, and the engine's own are temp
/// names.
pub(crate) fn create_rw(path: impl AsRef<Path>) -> Result<File> {
    make_rw(path.as_ref(), false)
}

/// `create_rw` of a file that is not there: one that stands under the name
/// is an error, and is left as it is.
pub(crate) fn create_rw_new(path: impl AsRef<Path>) -> Result<File> {
    make_rw(path.as_ref(), true)
}

fn make_rw(path: &Path, new: bool) -> Result<File> {
    named(make_rw_at(path, new), "making", path)
}

#[inline(always)]
fn make_rw_at(path: &Path, new: bool) -> Result<File> {
    door("creates a file");
    let plain = |p: &Path| {
        store_open(
            OpenOptions::new()
                .read(true)
                .create(true)
                .create_new(new)
                .write(true)
                .truncate(true),
            p,
        )
    };
    let f = match behind_given(path) {
        Behind::Fitted(_) | Behind::Plain => plain(path),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => plain(&v.real().join(name)),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => v.make(&name),
        Behind::One(o, name) if onefile::takes(&name) => return o.make(&name).and_then(File::ext),
        Behind::One(..) => plain(path),
    };
    f.map(File::os)
}

/// `File::open`: a file that exists, for reading.
pub(crate) fn open(path: impl AsRef<Path>) -> Result<File> {
    let path = path.as_ref();
    named(open_behind(path, behind(path)), "opening", path)
}

/// `open` of a file by the name a caller of the library gives it
/// (`behind_given`).
pub(crate) fn open_given(path: &Path) -> Result<File> {
    named(open_behind(path, behind_given(path)), "opening", path)
}

#[inline(always)]
fn open_behind(path: &Path, at: Behind) -> Result<File> {
    door("opens a file");
    let f = match at {
        Behind::Fitted(p) => return open(p),
        Behind::Plain => open_plain(path),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => open_plain(&v.real().join(name)),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => v.reopen_written(&name),
        Behind::One(o, name) => match o.reopen(&name, false) {
            Some(r) => return r.and_then(File::ext),
            None => open_plain(path),
        },
    };
    f.map(File::os)
}

/// A file that exists, opened for writing where the caller says, cut
/// nowhere.
pub(crate) fn open_write(path: impl AsRef<Path>) -> Result<File> {
    let path = path.as_ref();
    named(open_write_at(path), "opening", path)
}

#[inline(always)]
fn open_write_at(path: &Path) -> Result<File> {
    door("opens a file");
    let plain = |p: &Path| store_open(OpenOptions::new().write(true), p);
    let f = match behind(path) {
        Behind::Fitted(p) => return open_write(p),
        Behind::Plain => plain(path),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => plain(&v.real().join(name)),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => v.rewrite(&name, false),
        Behind::One(o, name) => match o.reopen(&name, true) {
            Some(r) => return r.and_then(File::ext),
            None => plain(path),
        },
    };
    f.map(File::os)
}

/// A file that exists, opened to be read and written where the caller
/// says, cut nowhere: a run's file an open resumes (`SegmentWriter::resume_run`).
pub(crate) fn open_rw(path: impl AsRef<Path>) -> Result<File> {
    let path = path.as_ref();
    named(open_rw_at(path), "opening", path)
}

#[inline(always)]
fn open_rw_at(path: &Path) -> Result<File> {
    door("opens a file");
    let plain = |p: &Path| store_open(OpenOptions::new().read(true).write(true), p);
    let f = match behind(path) {
        Behind::Fitted(p) => return open_rw(p),
        Behind::Plain => plain(path),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => plain(&v.real().join(name)),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => v.rewrite(&name, false),
        Behind::One(o, name) => match o.reopen(&name, true) {
            Some(r) => return r.and_then(File::ext),
            None => plain(path),
        },
    };
    f.map(File::os)
}

/// A file opened to be read and written at the offset its caller seeks
/// to, made if it is not there and cut nowhere: a log file reopened for
/// its next frames (`Wal::open_append`). Not opened to append, since an
/// append-mode write goes to the file's end whatever the cursor says.
pub(crate) fn open_append(path: impl AsRef<Path>) -> Result<File> {
    let path = path.as_ref();
    named(open_append_at(path), "opening", path)
}

#[inline(always)]
fn open_append_at(path: &Path) -> Result<File> {
    door("opens a file");
    let plain = |p: &Path| {
        store_open(
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false),
            p,
        )
    };
    let f = match behind(path) {
        Behind::Fitted(p) => return open_append(p),
        Behind::Plain => plain(path),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => plain(&v.real().join(name)),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => match v.rewrite(&name, true) {
            Err(e) if e.kind() == ErrorKind::NotFound => v.make(&name),
            r => r,
        },
        Behind::One(o, name) => match o.reopen(&name, true) {
            Some(r) => return r.and_then(File::ext),
            None => plain(path),
        },
    };
    f.map(File::os)
}

/// A store's lock file (`db::StoreLock`), made if it is not there and cut
/// nowhere: in the store's own directory whatever the store is kept
/// under, a file of no bytes that only the kernel's lock on it means
/// anything, and nothing the vault's door stands in front of.
pub(crate) fn open_lock(path: impl AsRef<Path>) -> Result<File> {
    let path = path.as_ref();
    let f = store_open(
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false),
        path,
    );
    named(f.map(File::os), "opening", path)
}

/// The store's directory `dir` open, and whether an exclusive `flock` on it
/// is held; or none where its filesystem locks no directory. Not held where
/// another program holds it shared, as no store does: the store's `LOCK`,
/// which its taker holds, then excludes alone until the lock is had
/// (`StoreLock::ask_dir`). One another holds exclusive is waited for
/// (`DIR_WAIT`), since a program that sweeps old files away holds each
/// directory so for as long as it reads it, as `systemd-tmpfiles` does under
/// `/tmp`; and then it is the refusal: a store's whose `LOCK` was removed, or
/// a program's, which nothing here tells apart.
pub(crate) fn lock_dir(dir: &Path) -> Result<Option<(File, bool)>> {
    use std::fs::TryLockError::{Error as Refused, WouldBlock};
    door("opens a directory");
    // A directory this process may write and not read is one it cannot open.
    let Ok(d) = OsFile::open(dir) else {
        return Ok(None);
    };
    let until = std::time::Instant::now() + DIR_WAIT;
    loop {
        match d.try_lock() {
            Ok(()) => return Ok(Some((File::os(d), true))),
            Err(Refused(_)) => return Ok(None),
            Err(WouldBlock) => {}
        }
        // Given up at once: a store that kept it shared would keep a second
        // one from being told from a program.
        match d.try_lock_shared() {
            Err(Refused(_)) => return Ok(None),
            // Asked once more, for an exclusive one given up in between.
            // Linux gives the shared one up where that is refused, and no
            // other system says so.
            Ok(()) => {
                let held = d.try_lock().is_ok();
                if !held {
                    let _ = d.unlock();
                }
                return Ok(Some((File::os(d), held)));
            }
            Err(WouldBlock) if std::time::Instant::now() >= until => {
                return Err(Error::new(
                    ErrorKind::WouldBlock,
                    format!(
                        "the directory of the store at {} is locked (flock): by another open of \
                         the store, whose `LOCK` file was removed, or by another program",
                        dir.display()
                    ),
                ));
            }
            Err(WouldBlock) => {}
        }
        #[cfg(all(test, target_os = "linux"))]
        tests::dir_found_locked(dir);
        dir_looked();
    }
}

/// A file opened to be written in place, made if it is not there and cut
/// nowhere if it is: a manifest slot.
pub(crate) fn open_slot(path: impl AsRef<Path>) -> Result<File> {
    let path = path.as_ref();
    named(open_slot_at(path), "opening", path)
}

#[inline(always)]
fn open_slot_at(path: &Path) -> Result<File> {
    door("opens a file");
    if IO_SEAMS.load(Ordering::Relaxed) & SEAM_TRACE != 0 {
        io_trace("open_slot", &real(path));
    }
    let plain = |p: &Path| {
        store_open(
            OpenOptions::new().write(true).create(true).truncate(false),
            p,
        )
    };
    let f = match behind(path) {
        Behind::Fitted(p) => return round(&p, |p| open_slot(p)),
        Behind::Plain => plain(path),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => plain(&v.real().join(name)),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => match v.rewrite(&name, false) {
            Err(e) if e.kind() == ErrorKind::NotFound => v.make(&name),
            r => r,
        },
        Behind::One(o, name) => match o.reopen(&name, true) {
            Some(r) => return r.and_then(File::ext),
            None => plain(path),
        },
    };
    f.map(File::os)
}

/// The page cache's pages of the file at `path` given back, for an open that
/// is about to trust what it reads there, which is then what the device
/// holds; whether any stayed, whose file `copy_held` then copies. It changes
/// nothing in the directory. `false` for a file that is not there.
///
/// A writeback that failed left its pages in the page cache clean: a read
/// finds them, and an fsync finds nothing to write and answers `Ok`, over
/// bytes the device never took. So the clean pages are given back, and a read
/// after this takes the device's. Where the kernel's count finds pages held
/// after it, those a process that died left dirty are written back and waited
/// for, which is no sync, and the ask is made again (`DROP_ASKS`). A
/// writeback that fails there answers nothing here: its pages are clean then,
/// and go with the rest.
///
/// A page still dirty is no better evidence, and is given back like the
/// others. One append makes the whole of its folio, the run of pages the
/// cache holds as one, count as dirty, over bytes whose first write failed;
/// where that failure was told to another description, a writeback asked
/// here then answers `Ok` over them, and the device reads as zeroes (seen
/// on ext4 of Linux 6.18).
///
/// A filesystem that is memory holds every page and has no writeback to fail:
/// a file there is taken as it is, under an overlay too (`over_memory`).
///
/// Off Linux, where there is neither the advice nor the count, every page is
/// held.
///
/// A page the device took may still be in the device's own cache, so a
/// sync is owed as before: the open's own, of a log it replays.
///
/// The length is the kernel's, which a failed append may leave past what the
/// device holds: the pages there, given back, read as zeroes, which end a
/// log's walk, and the open cuts the file at that end. The count misses no
/// page a read would find: it finds held a page under writeback, and one it
/// does not find is out of the cache or not filled, and is read again.
///
/// Under a cipher a segment is its envelope, the file on the device.
pub(crate) fn drop_pages(path: impl AsRef<Path>) -> Result<bool> {
    drop_pages_but(path, 0, 0)
}

/// `drop_pages` of a file whose own words say that a sync covered what
/// stands between its first `head` bytes and the place `from`: its pages
/// there are left, and the rest given back, from the start of the
/// filesystem's block that holds `from`, which is the least it writes.
pub(crate) fn drop_pages_but(path: impl AsRef<Path>, head: u64, from: u64) -> Result<bool> {
    let Some((path, _)) = kept_as(path.as_ref()) else {
        return Ok(false);
    };
    let f = match open(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        f => f?,
    };
    if cfg!(not(target_os = "linux")) {
        return Ok(f.len()? > 0);
    }
    let len = f.len()?;
    // A range that ends or begins inside a folio, the run of pages the
    // cache holds as one, leaves the folio whole, and a folio is aligned to
    // its own size: where the count finds pages held once they are written
    // back, the range is taken to wider boundaries, and the file whole at
    // the last.
    let steps = [f.block(), 128 << 10, 2 << 20, u64::MAX];
    let parts = |step: u64| {
        let (upto, from) = match head {
            0 => (0, 0),
            _ => (head.div_ceil(step).saturating_mul(step), from - from % step),
        };
        match from <= upto || from == 0 {
            // A length of nothing reaches the file's end, however it grew.
            true => [None, Some((0, 0))],
            false => [Some((0, upto.min(len))), (from < len).then_some((from, 0))],
        }
    };
    let twice = steps.into_iter().flat_map(|s| [s, s]);
    let whole = std::iter::repeat_n(u64::MAX, DROP_ASKS as usize);
    for step in twice.chain(whole) {
        let mut out = true;
        for (at, n) in parts(step).into_iter().flatten() {
            f.drop_range(at, n);
            if f.cached_pages(at, n) != Some(0) {
                out = false;
                let _ = f.written_back(at, n);
            }
        }
        if out || f.in_memory() {
            return Ok(false);
        }
    }
    Ok(!f.over_memory(path.parent().unwrap_or(&path)))
}

/// The file at `path`, whose pages the page cache keeps (`drop_pages`), made
/// the device's: copied to a new file (`copied_anew`), never written again
/// where it lies, since ext4 leaves a block whose first write failed marked
/// unwritten while its page counts as mapped, and the same bytes written
/// there and fsynced with an `Ok` read as zeroes once the cache is dropped.
/// The copy is synced whatever the policy: a file made anew is
/// no file of the store's until its bytes are on the device. The file's guard,
/// a name of the file it was, goes once its own is durable.
///
/// Whether another file stands at `path`: off Linux every page is written
/// again where it lies, but of a file with another name (`made_again`).
#[cold]
#[inline(never)]
pub(crate) fn copy_held(path: impl AsRef<Path>) -> Result<bool> {
    let path = path.as_ref();
    let Some((at, tmp)) = kept_as(path) else {
        return Ok(false);
    };
    let f = open(&at)?;
    let tmp = at.with_file_name(tmp);
    if cfg!(not(target_os = "linux")) {
        if !made_again(&f, &at, &tmp)? {
            return Ok(false);
        }
    } else {
        copied_anew(&f, &at, &tmp).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
    }
    #[cfg(feature = "cipher")]
    if let Behind::Vault(v, name) = behind(path) {
        v.view_anew(&name);
    }
    unguard(path)?;
    Ok(true)
}

/// `copy_held` where every page is held: `f`, the file at `at`, written again
/// where it lies, or copied at `tmp` where the file has another name, which
/// may be a checkpoint's, whose files nothing writes. Whether it was copied.
fn made_again(f: &File, at: &Path, tmp: &Path) -> Result<bool> {
    if unshared(at, tmp)? {
        sync_dir(at.parent().unwrap_or(at))?;
        return Ok(true);
    }
    written_again(f, at).map(|()| false)
}

/// `f`, the file at `at`, written again where it lies, and synced through
/// the handle that wrote it: the open's own sync of a slot came before, and
/// it removes files on the slot's word.
fn written_again(f: &File, at: &Path) -> Result<()> {
    let to = open_write(at)?;
    copy_bytes(f, &to)?;
    to.sync_data_at(at)
}

/// The file the device holds for `path`, its envelope under a cipher, and the
/// temp name it is copied under; none where a name has no envelope.
fn kept_as(path: &Path) -> Option<(PathBuf, &'static str)> {
    #[cfg(feature = "cipher")]
    if let Behind::Vault(v, name) = behind(path) {
        let at = match passes(&name) {
            true => Some(v.real().join(&name)),
            false => v.envelope(&name),
        };
        return at.map(|p| (p, HELD_ENVELOPE));
    }
    Some((own(path).into_owned(), HELD))
}

/// A store's one data file at `path`, whole, opened for the look its open
/// takes at its free room (`onefile::One::still_held`).
#[cfg(target_os = "linux")]
pub(crate) fn data_file(path: &Path) -> Result<File> {
    Ok(File::os(
        OsFile::options()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| said_at(e, "opening", path))?,
    ))
}

/// The temp names a held file is copied under (`copied_anew`), and room is
/// asked for under (`room_for`): of a seal's form, and of an envelope's under a
/// cipher, which an open sweeps.
pub(crate) const HELD: &str = "seal-held.tmp";
#[cfg(feature = "cipher")]
const HELD_ENVELOPE: &str = "x-held.tmp";

/// `f`, the file at `path`, made anew: its bytes copied to `tmp`, that file
/// synced and renamed over `path`, and the directory synced, so that a crash
/// at any step leaves `path` naming one of the two whole. By the system's own
/// calls: the copy is the directory's, as the file is, where a store kept in
/// one file would take the temp name into its table.
#[cold]
#[inline(never)]
fn copied_anew(f: &File, path: &Path, tmp: &Path) -> Result<()> {
    let to = create_plain(tmp).map(File::os)?;
    copy_bytes(f, &to)?;
    to.sync_all().map_err(sync_failed)?;
    std::fs::rename(tmp, path).map_err(|e| said_at(e, "renaming a file to", path))?;
    sync_dir(path.parent().unwrap_or(path))
}

/// Every byte `f` reads as, written to `to` at its place.
fn copy_bytes(f: &File, to: &File) -> Result<()> {
    let len = f.len()?;
    let mut buf = Vec::new();
    for at in (0..len).step_by(COPY_STEP) {
        buf.resize((COPY_STEP as u64).min(len - at) as usize, 0);
        f.read_exact_at(&mut buf, at)?;
        to.write_all_at(&buf, at)?;
    }
    Ok(())
}

/// What `copy_bytes` reads and writes at once.
const COPY_STEP: usize = 1 << 20;

/// Whether the device has room for `len` bytes more beside the store in
/// `dir`; a refusal is the answer where it has not. For a step that is made
/// whole once it is begun (`Db::close_cut_run`).
///
/// It has none where its filesystem has fewer bytes free, by its own count,
/// and then nothing is written. Otherwise it is asked by writing them, in a
/// file of the directory's own that is gone again as this returns, whatever
/// form the store is kept in: a filesystem keeps some of what it counts for
/// itself or for root, and one under a quota may count what the store is not
/// to have. Bytes that do not compress, as zeros do to nothing.
///
/// While the answer stands a store of one file makes its data file longer by
/// what its files ask for and no more.
#[cold]
#[inline(never)]
pub(crate) fn room_for(dir: &Path, len: u64) -> Result<Given> {
    #[cfg(feature = "cipher")]
    let at = under(dir).map_or_else(|| dir.join(HELD), |v| v.real().join(HELD_ENVELOPE));
    #[cfg(not(feature = "cipher"))]
    let at = dir.join(HELD);
    let f = create_plain(&at).map(File::os)?;
    let asked = if f.bytes_free().is_some_and(|free| free < len) {
        Err(Error::from_raw_os_error(libc::ENOSPC))
    } else {
        let mut bytes = vec![0; len.min(COPY_STEP as u64) as usize];
        let mut word = len;
        (0..len).step_by(COPY_STEP).try_for_each(|o| {
            let n = (len - o).min(COPY_STEP as u64) as usize;
            for to in bytes[..n].chunks_mut(8) {
                // xorshift64.
                word ^= word << 13;
                word ^= word >> 7;
                word ^= word << 17;
                to.copy_from_slice(&word.to_le_bytes()[..to.len()]);
            }
            f.write_all_at(&bytes[..n], o)
        })
    };
    let _ = std::fs::remove_file(&at);
    asked.map(|()| one_of(dir).map(|o| o.exactly()))
}

/// Room the device was asked for and has (`room_for`).
pub(crate) type Given = Option<onefile::Exactly>;

/// Whether the filesystem gives `file` a second name, asked by giving it
/// `probe`, gone again as this returns, for a step that writes more where it
/// gives none (`Db::name_run`). No is a refusal for good alone
/// (`Linked::NoLinks`): any other says nothing of the next link.
#[cold]
#[inline(never)]
pub(crate) fn takes_links(file: &Path, probe: &Path) -> bool {
    match hard_link(file, probe) {
        Ok(Linked::NoLinks(_)) => false,
        Ok(Linked::Made) => {
            let _ = remove_file(probe);
            true
        }
        Err(_) => true,
    }
}

/// A manifest slot's bytes made durable as the page cache holds them: an
/// fdatasync of `f`, the file at `path` as the open read it, recorded once
/// it has returned. `failed` is a test's: the error the fdatasync answers
/// in its place, so a failure is never recorded.
pub(crate) fn sync_slot(
    f: &File,
    path: impl AsRef<Path>,
    failed: Option<std::io::Error>,
) -> Result<()> {
    match failed {
        Some(e) => Err(e),
        // A slot is a file of the directory's own.
        None => f.plain().sync_data(),
    }
    .map_err(|e| said(sync_failed(wanted(e, SYNCS)), "syncing", path.as_ref()))?;
    note_file("sync_slot", path, f);
    Ok(())
}

/// `std::fs::read`: the file's bytes. The tests' only.
#[cfg(feature = "cipher")]
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn read(path: impl AsRef<Path>) -> Result<Vec<u8>> {
    use crate::bytes::Bytes;
    let path = path.as_ref();
    match behind(path) {
        Behind::Fitted(p) => read(p),
        Behind::Plain => read_plain(path),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => read_plain(&v.real.join(name)),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => {
            let page = v.page_of(&name)?;
            let _held = v.pager.hold();
            let src = MmapBytes::paged(page);
            let mut buf = vec![0u8; src.len() as usize];
            src.read_at(0, &mut buf)?;
            v.pager.check()?;
            Ok(buf)
        }
        Behind::One(o, name) => match o.reopen(&name, false) {
            Some(f) => {
                let f = f?;
                let mut buf = vec![0u8; f.len() as usize];
                f.read_exact_at(&mut buf, 0)?;
                Ok(buf)
            }
            None => read_plain(path),
        },
    }
}

/// A plain file copied and synced through the handle that wrote it
/// (`copy_synced`).
fn plain_copy_synced(from: &Path, to: &Path) -> Result<u64> {
    let mut src = open_plain(from)?;
    let mut out = OsFile::create_new(to)?;
    let n = std::io::copy(&mut src, &mut out)?;
    out.sync_all().map_err(sync_failed)?;
    trace_file_synced(to);
    Ok(n)
}

/// A file synced through a handle of its own, written to the trace as
/// `sync_file` is: the trace names a file's sync wherever it is issued.
fn trace_file_synced(path: &Path) {
    if IO_SEAMS.load(Ordering::Relaxed) & SEAM_TRACE != 0 {
        io_trace("sync_file", path);
    }
}

/// A copy of `from` made at `to`, synced through the handle that wrote it:
/// a description opened after the copy's writes would not be told of a
/// writeback error recorded before it was opened, and would answer `Ok`
/// over what the device lost. `to` is a new name: one that stands may be a
/// link to another store's file, and is refused, but for a copy within a
/// store kept in one file, whose table's names are no links: there it is
/// replaced. The bytes copied.
pub(crate) fn copy_synced(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<u64> {
    let (from, to) = (from.as_ref(), to.as_ref());
    named(copy_synced_at(from, to), "making a copy at", to)
}

#[inline(always)]
fn copy_synced_at(from: &Path, to: &Path) -> Result<u64> {
    door("copies a file");
    match (behind(from), behind(to)) {
        (Behind::Fitted(f), _) => copy_synced(f, to),
        (_, Behind::Fitted(t)) => copy_synced(from, t),
        (Behind::Plain, Behind::Plain) => plain_copy_synced(from, to),
        // A file of a store's data file is copied out of it, into a file
        // of its own, synced through the handle that wrote it
        // (`One::copy_out`); any other file of that store's directory is
        // the directory's.
        (Behind::One(o, name), Behind::Plain) => match o.copy_out(&name, to) {
            Some(r) => r.inspect(|_| trace_file_synced(to)),
            None => plain_copy_synced(from, to),
        },
        // Within a store kept in one file, each side where its name puts
        // it: the table's files in the data file, the directory's own in
        // the directory.
        (Behind::One(o, _), Behind::One(w, _)) if Arc::ptr_eq(&o, &w) => {
            let (mut src, mut out) = (open(from)?, create(to)?);
            expect(to, src.len()?);
            let mut buf = vec![0u8; 1 << 20];
            let mut n = 0u64;
            loop {
                let got = src.read(&mut buf)?;
                if got == 0 {
                    break;
                }
                out.write_all(&buf[..got])?;
                n += got as u64;
            }
            out.sync_all().map_err(sync_failed)?;
            trace_file_synced(to);
            Ok(n)
        }
        _ => Err(Error::new(
            ErrorKind::Unsupported,
            "a copy of a file of a store under a cipher",
        )),
    }
}

/// Whether the system takes `path` for a name at all, asked of a path a
/// caller gives before anything is made under it: its refusal of one too
/// long, in words. What stands there, or that nothing does, is not said.
/// The door's own calls take a name of the engine's, which it keeps within
/// what a directory holds (`behind`).
pub(crate) fn takes_name(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(e) if crate::error::raw_code(&e) == Some(libc::ENAMETOOLONG) => {
            let words = format!("{} is too long a name for the system: {e}", path.display());
            Err(reworded(&e, words))
        }
        _ => Ok(()),
    }
}

/// `std::fs::metadata` of a directory, answered as whether it is there:
/// the error where it is not.
pub(crate) fn dir_exists(dir: impl AsRef<Path>) -> Result<()> {
    let dir = dir.as_ref();
    match locate(dir) {
        None => named(std::fs::metadata(dir).map(|_| ()), "reading", dir),
        Some(_) => Err(Error::new(
            ErrorKind::Unsupported,
            "a directory inside a store under a cipher",
        )),
    }
}

/// The names a guard stands beside (`guard`), process-wide as the door
/// is: how many, read beside every removal and rename, and the names.
static GUARDED: AtomicUsize = AtomicUsize::new(0);
static GUARDS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The guard of `path`: its name with `.guard` after it, in the same
/// directory, so a store under a cipher passes it to the directory where
/// it passes the file (`passes`).
///
/// The name is the one the directory holds the file under (`fit`), so a
/// guard of a file whose own name is past what a directory takes stands
/// beside its short form, and the open that strips the suffix finds that.
pub(crate) fn guard_path(path: &Path) -> PathBuf {
    let path = own(path);
    let mut g = path.as_os_str().to_os_string();
    g.push(GUARD_SUFFIX);
    PathBuf::from(g)
}

/// The suffix a guard's name carries.
pub(crate) const GUARD_SUFFIX: &str = ".guard";

/// The empty file a store leaves where it kept a directory failure it could
/// not guard (`Db::guard_names`), or where any other sync of the directory
/// failed (`sync_dir`, `HeldDir::sync`): the next open makes an entry anew for
/// every log file, run temp name and range's note it lists and for the slots,
/// syncs the directory and removes it.
pub(crate) const DIR_LOST_MARK: &str = "dir-lost";

/// The mark left in `dir` (`DIR_LOST_MARK`). It asks for no sync, since past a
/// stop of the machine the directory reads as the device has it. Where the
/// directory takes no new entry, nothing more is promised than without it.
#[cold]
#[inline(never)]
pub(crate) fn mark_dir_lost(dir: &Path) {
    let _ = create(dir.join(DIR_LOST_MARK));
}

/// A second directory entry made for the file at `path`, a hard link
/// under its guard's name, after a directory fsync that was to make
/// `path`'s own entry durable failed (`Db::dir_barrier`): Linux may drop
/// what a failed sync was to write and answer a later one `Ok`, so the
/// entry the failure was for is never trusted again in this boot, and a
/// new operation on the directory is made instead, which the caller's
/// next fsync of the directory covers as any operation after it. The
/// guard stands until the file goes: its removal or its rename through
/// the door unlinks the guard first (`unguard`), so a guard never names
/// the inode under another name, and an open that finds a guard whose
/// file is not there gives the file its name back from it. Nothing is made
/// where links are refused for good.
///
/// The name is on the list, and the count up, before the link is made, and
/// the list is held until it is: another thread's removal or rename of the
/// file finds the name and waits for the link, or has gone by, and its look
/// after its own change finds it (`unguard`'s callers). Listed after the
/// link, a file retired between the two kept a guard, which the next open
/// gave its name back from.
pub(crate) fn guard(path: &Path) -> Result<Linked> {
    let g = guard_path(path);
    let mut gs = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    let listed = list_guard(&mut gs, path);
    let r = match hard_link(path, &g) {
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(Linked::Made),
        r => r,
    };
    #[cfg(all(test, target_os = "linux"))]
    tests::guard_linked(path);
    if listed && !matches!(r, Ok(Linked::Made)) {
        gs.pop();
        GUARDED.store(gs.len(), Ordering::SeqCst);
    }
    r
}

/// `path` put on the list of the names guarded, last: whether it was not
/// there.
fn list_guard(gs: &mut Vec<PathBuf>, path: &Path) -> bool {
    let path = own(path);
    let new = !gs.iter().any(|p| *p == *path);
    if new {
        gs.push(path.to_path_buf());
        GUARDED.store(gs.len(), Ordering::SeqCst);
    }
    new
}

/// The entry of the file at `path` made anew: renamed to its guard's name
/// and back, two operations on the directory that the caller's next fsync of
/// it covers, as it covers a guard's link. The file has one of the two names
/// at every instant, and a crash between them leaves the guard's, which an
/// open gives the file its own back from. Where a guard stands beside it the
/// name between is the guard's with the suffix twice, and the guard stays
/// until the caller's fsync has answered (`unguard`): a crash between the two
/// leaves the guard, which gives the file its name back, and the name between
/// for the guard. For an open alone, which nothing
/// else of the store runs beside: in the store's life another thread
/// removes or opens the file by its name.
#[cold]
#[inline(never)]
pub(crate) fn renew_entry(path: &Path) -> Result<()> {
    // Off the list for the two renames, the first of which would take the
    // guard away with the name it leaves.
    let guarded = {
        let fitted = own(path);
        let mut gs = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
        let at = gs.iter().position(|p| *p == *fitted);
        if let Some(i) = at {
            gs.swap_remove(i);
            GUARDED.store(gs.len(), Ordering::Relaxed);
        }
        at.is_some()
    };
    let mut between = guard_path(path);
    if guarded {
        between = guard_path(&between);
    }
    rename(path, &between)?;
    rename(&between, path)?;
    if guarded {
        adopt_guard(path);
    }
    Ok(())
}

/// The file at `path` made anew under its name in one step, by a copy
/// (`copied_anew`): `renew_entry` for a file an open asks for before it gives
/// a guarded one its name back, a manifest's slot, or that has no name in the
/// directory but its envelope's. A file of a store's one data file has none
/// either way.
#[cold]
#[inline(never)]
pub(crate) fn made_anew(path: &Path) -> Result<()> {
    if matches!(behind(path), Behind::One(o, name) if o.holds(&name)) {
        return Ok(());
    }
    let Some((at, tmp)) = kept_as(path) else {
        return Ok(());
    };
    let f = open(&at)?;
    let tmp = at.with_file_name(tmp);
    copied_anew(&f, &at, &tmp).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// A guard an open found beside its file, kept as `guard` keeps one.
pub(crate) fn adopt_guard(path: &Path) {
    list_guard(&mut GUARDS.lock().unwrap_or_else(|e| e.into_inner()), path);
}

/// The guards of the files in `dir` forgotten, unlinked nowhere: a store's
/// close, whose files the next open finds the guards of again.
pub(crate) fn forget_guards(dir: &Path) {
    let mut gs = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    gs.retain(|p| p.parent() != Some(dir));
    GUARDED.store(gs.len(), Ordering::SeqCst);
}

/// Whether `path` stands guarded, for a test.
#[cfg(feature = "testing")]
pub(crate) fn guarded(path: &Path) -> bool {
    let fitted = own(path);
    let path: &Path = &fitted;
    GUARDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|p| p == path)
}

/// The guard of `path` unlinked before `path` is removed or renamed, and
/// forgotten: first, so that a crash between the two leaves the file
/// with no guard -- a name an open reads as it always did -- and never a
/// guard whose file has gone, which an open would give the name back.
#[cold]
#[inline(never)]
pub(crate) fn unguard(path: &Path) -> Result<()> {
    let fitted = own(path);
    let path: &Path = &fitted;
    #[cfg(all(test, target_os = "linux"))]
    tests::UNGUARDED.lock().unwrap().push(path.to_path_buf());
    let mut gs = GUARDS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(i) = gs.iter().position(|p| p == path) else {
        return Ok(());
    };
    let g = guard_path(path);
    let r = match locate(&g) {
        None => {
            #[cfg(all(test, target_os = "linux"))]
            tests::unlink_fails(&g)?;
            std::fs::remove_file(&g)
        }
        Some((v, name)) if passes(&name) => std::fs::remove_file(v.real().join(name)),
        Some((v, name)) => v.remove(&name),
    };
    match r {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    gs.swap_remove(i);
    GUARDED.store(gs.len(), Ordering::SeqCst);
    Ok(())
}

/// The file at `path`, which holds what the store's history does not,
/// emptied and synced and then removed: its name may come back at a power
/// cut that loses the removal, and holds nothing then. One that has another
/// name than its guard is removed as it stands, since its bytes are that
/// name's too: a copy of the store made by links.
#[cold]
#[inline(never)]
pub(crate) fn remove_emptied(path: &Path) -> Result<()> {
    unguard(path)?;
    let f = open_write(path)?;
    if f.links()? == Some(1) {
        f.set_len(0)?;
        f.sync_data()?;
    }
    drop(f);
    remove_file(path)
}

/// `std::fs::rename`. The file's guard goes before its old name does, and
/// is looked for again once that has gone, as at a removal. An error is so
/// not always of a file that stands where it did: where the guard found at
/// the second look cannot be unlinked, the file is under `to` already. A
/// caller that takes the error as "not renamed" leaves a file no manifest
/// names, as a kill after the rename does, and the open sweeps it. Only a
/// log file kept as the spare is renamed under a name that can have a
/// guard: a seal, a merge and a form's build each rename a temp name of
/// their own.
pub(crate) fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<()> {
    let (from, to) = (from.as_ref(), to.as_ref());
    named(rename_at(from, to), "renaming a file to", to)
}

#[inline(always)]
fn rename_at(from: &Path, to: &Path) -> Result<()> {
    door("renames a file");
    if GUARDED.load(Ordering::Relaxed) != 0 {
        unguard(from)?;
    }
    #[cfg(all(test, target_os = "linux"))]
    tests::between_unlinks(from);
    rename_only(from, to)?;
    if GUARDED.load(Ordering::SeqCst) != 0 {
        unguard(from)?;
    }
    Ok(())
}

/// `std::fs::rename` of a directory the caller names, a checkpoint's: by
/// its own name, however long, which no store of this process's stands
/// behind.
pub(crate) fn rename_dir(from: &Path, to: &Path) -> Result<()> {
    door("renames a directory");
    std::fs::rename(from, to).map_err(|e| said_at(e, "renaming a directory to", to))
}

fn rename_only(from: &Path, to: &Path) -> Result<()> {
    match (behind(from), behind(to)) {
        // A file the table holds keeps its home under its new name, whole.
        (Behind::One(o, a), Behind::Fitted(_)) if o.holds(&a) && from.parent() == to.parent() => {
            let b = to.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            o.rename(&a, b)
                .map(|_| ())
                .ok_or_else(|| Error::other("a rename of a file the table lost"))
        }
        (Behind::Fitted(f), _) => rename_only(&f, to),
        (_, Behind::Fitted(t)) => rename_only(from, &t),
        (Behind::Plain, Behind::Plain) => std::fs::rename(from, to),
        #[cfg(feature = "cipher")]
        (Behind::Vault(v, a), Behind::Vault(w, b))
            if same_vault(&v, &w) && passes(&a) == passes(&b) =>
        {
            if passes(&a) {
                std::fs::rename(v.real().join(a), v.real().join(b))
            } else {
                v.rename(&a, &b)
            }
        }
        // In a store kept in one file: a file of the table is renamed in
        // the table, and a file of the directory's own in the directory,
        // where a name of the table it takes is the table's no longer.
        (Behind::One(o, a), Behind::One(w, b)) if Arc::ptr_eq(&o, &w) => {
            if o.rename(&a, &b).is_some() {
                return Ok(());
            }
            std::fs::rename(from, to)?;
            let _ = o.remove(&b);
            Ok(())
        }
        (Behind::One(o, a), Behind::Plain) if !o.holds(&a) => std::fs::rename(from, to),
        (Behind::Plain, Behind::One(..)) => std::fs::rename(from, to),
        (Behind::One(..), _) => Err(Error::new(
            ErrorKind::Unsupported,
            "a rename of a file of the store's data file out of the store",
        )),
        #[cfg(feature = "cipher")]
        _ => Err(Error::new(
            ErrorKind::Unsupported,
            "a rename between a store under a cipher and somewhere else",
        )),
    }
}

/// A file being written, opened to be mapped by its writer, and what the
/// mapping holds on it: the file as `open` gives it, and for a store under
/// a cipher the hold that keeps the store's cache from giving the file's
/// memory back under the mapping (`Mapped`).
pub(crate) fn open_mapped(path: impl AsRef<Path>) -> Result<(File, Mapped)> {
    let path = path.as_ref();
    named(open_mapped_at(path), "opening", path)
}

#[inline(always)]
fn open_mapped_at(path: &Path) -> Result<(File, Mapped)> {
    door("maps a file");
    match behind(path) {
        Behind::Fitted(p) => open_mapped(p),
        Behind::Plain => Ok((File::os(open_plain(path)?), Mapped(None))),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => {
            Ok((File::os(open_plain(&v.real().join(name))?), Mapped(None)))
        }
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => {
            let (file, mem) = v.map_written(&name)?;
            Ok((File::os(file), Mapped(Some((v, mem)))))
        }
        Behind::One(o, name) => match o.reopen(&name, false) {
            Some(f) => Ok((File::ext(f?)?, Mapped(None))),
            None => Ok((File::os(open_plain(path)?), Mapped(None))),
        },
    }
}

/// What came of a link asked for (`hard_link`).
#[must_use = "what the caller does where links are refused for good"]
pub(crate) enum Linked {
    Made,
    /// Refused as every such link is, by the filesystem, by the kernel or
    /// by what the process is let ask (`takes_no_link`), with the refusal.
    /// Asked again it is refused again, so the caller does without: a copy
    /// where the link was a name for the bytes, a merge where it was a
    /// partition's, a new entry of the file's own where it was a guard.
    NoLinks(Error),
}

/// Whether `e` says that what was asked is not to be had here, whoever asks
/// it again: a call or a request the filesystem does not have, or one the
/// kernel or a filter of the process's calls refuses.
#[cold]
#[inline(never)]
pub(crate) fn not_here(e: &Error) -> bool {
    let codes = [
        libc::ENOSYS,
        libc::EOPNOTSUPP,
        libc::ENOTSUP,
        libc::ENOTTY,
        libc::EINVAL,
        libc::EPERM,
        libc::EACCES,
        libc::ENODEV,
        libc::EBADF,
        libc::ENOLCK,
    ];
    match crate::error::raw_code(e) {
        Some(c) => codes.contains(&c),
        None => e.kind() == ErrorKind::Unsupported,
    }
}

/// `e`, the refusal of a call a store is not kept without, in words that
/// say which where it says the call is not to be had here (`not_here`);
/// any other error as it came.
#[cold]
#[inline(never)]
pub(crate) fn wanted(e: Error, what: &str) -> Error {
    if !not_here(&e) {
        return e;
    }
    context(e, &format!("a store needs {what}, which is refused here"))
}

/// Bytes of the kernel's generator (`crypt::random`), or its refusal in
/// words (`wanted`).
#[cfg(feature = "cipher")]
fn drawn(buf: &mut [u8]) -> Result<()> {
    random(buf).map_err(|e| wanted(e, "the kernel's random bytes (getrandom) for its keys"))
}

/// Whether a link's refusal says the filesystem, or the file, takes none
/// at all, so that the same link asked again is refused again.
#[cold]
#[inline(never)]
pub(crate) fn takes_no_link(e: &Error) -> bool {
    not_here(e) || matches!(crate::error::raw_code(e), Some(libc::EMLINK | libc::EXDEV))
}

/// `std::fs::hard_link`, the one way the engine links a file: a refusal for
/// good is an answer and not an error (`Linked::NoLinks`), so that no
/// caller asks for a link without saying what it does where there is none.
pub(crate) fn hard_link(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<Linked> {
    let (from, to) = (from.as_ref(), to.as_ref());
    match named(link(from, to), "linking a file to", to) {
        Ok(()) => Ok(Linked::Made),
        Err(e) if takes_no_link(&e) => Ok(Linked::NoLinks(e)),
        Err(e) => Err(e),
    }
}

fn link(from: &Path, to: &Path) -> Result<()> {
    door("links a file");
    match (behind(from), behind(to)) {
        // A file the table holds keeps its home under its new name, whole.
        (Behind::One(o, a), Behind::Fitted(_)) if o.holds(&a) && from.parent() == to.parent() => {
            let b = to.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            o.link(&a, b)
                .unwrap_or_else(|| Err(Error::other("a link of a file the table lost")))
        }
        (Behind::Fitted(f), _) => link(&f, to),
        (_, Behind::Fitted(t)) => link(from, &t),
        (Behind::Plain, Behind::Plain) => std::fs::hard_link(from, to),
        #[cfg(feature = "cipher")]
        (Behind::Vault(v, a), Behind::Vault(w, b))
            if same_vault(&v, &w) && passes(&a) == passes(&b) =>
        {
            if passes(&a) {
                std::fs::hard_link(v.real().join(a), v.real().join(b))
            } else {
                v.link(&a, &b)
            }
        }
        // In a store kept in one file: a file of the table gains a name
        // in the table, a file of the directory's own a link in it.
        (Behind::One(o, a), Behind::One(w, b)) if Arc::ptr_eq(&o, &w) => match o.link(&a, &b) {
            Some(r) => r,
            None => std::fs::hard_link(from, to),
        },
        (Behind::One(o, a), Behind::Plain) if !o.holds(&a) => std::fs::hard_link(from, to),
        (Behind::Plain, Behind::One(..)) => std::fs::hard_link(from, to),
        // A link out of the data file is refused, as a link across
        // filesystems is: a caller that wants the file elsewhere copies
        // it (`copy`).
        (Behind::One(..), _) => Err(Error::new(
            ErrorKind::Unsupported,
            "a link to a file of the store's data file from outside the store",
        )),
        #[cfg(feature = "cipher")]
        _ => Err(Error::new(
            ErrorKind::Unsupported,
            "a link between a store under a cipher and somewhere else",
        )),
    }
}

/// The file at `from` taken out of service: renamed to `dead`, for its
/// caller to unlink later, and true; or removed now, and false, where the
/// rename fails or the store is under a cipher. A form file's envelope is
/// found there by its segment's (`Vault::companion`), so one kept under
/// another name would be taken back into service, and the unlink of that
/// name could fall on the envelope of the file built in its place.
pub(crate) fn put_aside(from: impl AsRef<Path>, dead: &Path) -> bool {
    let from = from.as_ref();
    if under(from.parent().unwrap_or(from)).is_none() && rename(from, dead).is_ok() {
        return true;
    }
    let _ = remove_file(from);
    false
}

/// `std::fs::remove_file`. The file's guard goes first, and is looked for
/// again once the file has gone: one made in between was made of a file
/// that stood, and names it still. The kernel orders the link before the
/// unlink, and the count goes up before the link (`guard`), so the second
/// look sees it.
pub(crate) fn remove_file(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    named(remove_file_at(path), "removing", path)
}

#[inline(always)]
fn remove_file_at(path: &Path) -> Result<()> {
    door("removes a file");
    if GUARDED.load(Ordering::Relaxed) != 0 {
        unguard(path)?;
    }
    #[cfg(all(test, target_os = "linux"))]
    if tests::between_unlinks(path) {
        return Err(Error::other(
            "a test's failure between the guard's unlink and the file's",
        ));
    }
    remove_only(path)?;
    if GUARDED.load(Ordering::SeqCst) != 0 {
        unguard(path)?;
    }
    Ok(())
}

fn remove_only(path: &Path) -> Result<()> {
    #[cfg(all(test, target_os = "linux"))]
    tests::unlink_fails(path)?;
    match behind(path) {
        Behind::Fitted(p) => remove_only(&p),
        Behind::Plain => std::fs::remove_file(path),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => std::fs::remove_file(v.real().join(name)),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => v.remove(&name),
        Behind::One(o, name) => match o.remove(&name) {
            Some(()) => Ok(()),
            None => std::fs::remove_file(path),
        },
    }
}

/// `std::fs::remove_dir`: a directory a creation made, given back empty
/// when the creation is refused (`Db::create`).
pub(crate) fn remove_dir(path: impl AsRef<Path>) -> Result<()> {
    door("removes a directory");
    let path = path.as_ref();
    named(std::fs::remove_dir(path), "removing", path)
}

/// Whether `f`, a lock's file (`open_lock`), is the file `path` names now:
/// the same device and inode. A lock taken on a file unlinked between its
/// open and its `flock` excludes nothing, since the next open makes a new
/// file under the name. False where the name is gone.
pub(crate) fn is_at(f: &File, path: impl AsRef<Path>) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let Kept::Os(held) = f.kept() else {
        return Ok(false);
    };
    let held = held.metadata()?;
    let path = path.as_ref();
    match std::fs::metadata(path) {
        Ok(m) => Ok(m.dev() == held.dev() && m.ino() == held.ino()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(said(e, "reading", path)),
    }
}

/// `Path::exists`.
pub(crate) fn exists(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    match behind(path) {
        Behind::Fitted(p) => exists(p),
        Behind::Plain => path.exists(),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => v.real().join(name).exists(),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => v.files().contains_key(&name),
        Behind::One(o, name) => o.holds(&name) || path.exists(),
    }
}

/// Whether something is at `path`, a path of no store of this process's; an
/// error where the system does not say, which `exists` reads as nothing there.
pub(crate) fn try_exists(path: &Path) -> Result<bool> {
    named(path.try_exists(), "looking for", path)
}

/// Whether `path`'s bytes are in the directory: the file, or under a
/// cipher the envelope a slot read named for it.
pub(crate) fn on_device(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    note("on_device", path);
    match behind(path) {
        Behind::Fitted(p) => on_device(p),
        Behind::Plain => path.exists(),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => v.real().join(name).exists(),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => v.on_device(&name),
        Behind::One(o, name) => o
            .on_device(&name)
            .map_or_else(|| path.exists(), |r| r.unwrap_or(false)),
    }
}

/// Whether the data file of the store in one file at `dir` holds each of the
/// segments `names` at the place a slot lists it for in `rows`, whichever
/// slot the table was made of (`One::row_stands`). The rows of the files
/// beside them, which a store makes again, are not asked for, and a segment
/// with no row counts as there.
pub(crate) fn rows_stand(dir: &Path, names: &[String], rows: &[onefile::Row]) -> bool {
    let stands = |one: &One, name: &str| {
        let row = rows.iter().find(|r| r.0 == name);
        row.is_none_or(|r| one.row_stands(r))
    };
    names.iter().all(|n| match behind(&dir.join(n)) {
        Behind::One(one, name) => stands(&one, &name),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => {
            let disk = v.files().get(&name).and_then(|e| e.disk.clone());
            let (one, disk) = (v.one(), disk.map(|d| d.name()));
            one.zip(disk).is_none_or(|(one, disk)| stands(one, &disk))
        }
        Behind::Plain | Behind::Fitted(_) => true,
    })
}

/// The envelope a slot read named for `path`, where it is a place in the
/// data file, read through the tag of every chunk, beside the cache: the
/// error of the first that fails. Nothing is asked of an envelope that is a
/// file of the directory, whose name nothing else is written under, nor of a
/// file in the clear, which its own checksums answer for.
pub(crate) fn place_reads_whole(path: impl AsRef<Path>) -> Result<()> {
    match behind(path.as_ref()) {
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => v.place_reads_whole(&name),
        _ => Ok(()),
    }
}

/// The name a message of the store's gives the file `name` of the store at
/// `dir`: in the clear its own, and under a cipher its label (`label`),
/// since the engine's names carry keys.
pub(crate) fn shown(dir: impl AsRef<Path>, name: &str) -> String {
    match under(dir.as_ref()) {
        #[cfg(feature = "cipher")]
        Some(v) => label(name, v.files().get(name).and_then(|e| e.disk.as_ref())),
        #[cfg(not(feature = "cipher"))]
        Some(v) => match v {},
        None => name.to_string(),
    }
}

/// What the cache and the store's messages call the engine's file `name`,
/// whose envelope is `disk` where it has one. The engine's names carry
/// keys -- a partition's are its fences, the first bytes of two keys, which
/// a store under a cipher keeps out of its directory -- and a message is
/// written to whatever logs it. So the label is the name's first field and
/// its extension, which say what kind of file it is (the cache's counts of
/// what it gave back by kind, `pager::Paged`'s test of a form file),
/// around the envelope's name in the directory, which says nothing the
/// directory does not.
#[cfg(feature = "cipher")]
fn label(name: &str, disk: Option<&Disk>) -> String {
    let field = name.split('-').next().unwrap_or_default();
    let ext = name
        .rfind('.')
        .filter(|&i| !name[i..].contains('-'))
        .map_or("", |i| &name[i..]);
    match disk {
        Some(d) => format!("{field}-{}{ext}", d.name()),
        None => format!("{field}-unwritten{ext}"),
    }
}

/// Whether the store at `dir`, under a cipher, holds any segment's
/// envelope; never for a store in the clear.
pub(crate) fn holds_envelopes(dir: impl AsRef<Path>) -> Result<bool> {
    match under(dir.as_ref()) {
        Some(v) => v.holds_segments(),
        None => Ok(false),
    }
}

/// `Path::is_dir`, of a store's directory by the caller's path.
pub(crate) fn is_dir(path: &Path) -> bool {
    path.is_dir()
}

/// `Path::is_file`.
pub(crate) fn is_file(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    match behind(path) {
        Behind::Fitted(p) => is_file(p),
        Behind::Plain => path.is_file(),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => v.real().join(name).is_file(),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => v.files().contains_key(&name),
        Behind::One(o, name) => o.holds(&name) || path.is_file(),
    }
}

/// The file's length.
pub(crate) fn len(path: impl AsRef<Path>) -> Result<u64> {
    let path = path.as_ref();
    named(len_at(path), "reading the length of", path)
}

#[inline(always)]
fn len_at(path: &Path) -> Result<u64> {
    match behind(path) {
        Behind::Fitted(p) => len(p),
        Behind::Plain => len_plain(path),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => len_plain(&v.real().join(name)),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => v.len(&name),
        Behind::One(o, name) => match o.len(&name) {
            Some(n) => Ok(n),
            None => len_plain(path),
        },
    }
}

/// The file at `path` made this name's alone, for a caller about to write it:
/// one with another name, here or in a directory this store cannot see (a
/// checkpoint's link, `Db::checkpoint`), is copied at `by`, a temporary name an
/// open sweeps, and the copy renamed over this one. A copy that fails leaves
/// nothing at `by`. The file's guard is a name of the store's own (`guard`) and
/// is no reason to copy; it stands, since it may be the one name the device
/// has, and goes with the file. Nothing under a cipher, where a checkpoint is
/// refused, nor in a store kept in one file, which answers for the files of
/// its data file, whose checkpoint is a copy, and for a run's, a file of the
/// directory's that a checkpoint may share.
/// Whether it was copied: an open made before is then of the other file.
pub(crate) fn unshared(path: &Path, by: &Path) -> Result<bool> {
    match behind(path) {
        Behind::Fitted(p) => return unshared(&p, by),
        Behind::Plain => {}
        _ => return Ok(false),
    }
    use std::os::unix::fs::MetadataExt;
    let at = named(std::fs::symlink_metadata(path), "reading", path)?;
    let guards = || {
        let same = |g: std::fs::Metadata| (g.dev(), g.ino()) == (at.dev(), at.ino());
        std::fs::symlink_metadata(guard_path(path)).is_ok_and(same)
    };
    if at.nlink() == 1 || at.nlink() == 2 && guards() {
        return Ok(false);
    }
    let _ = remove_file(by);
    copy_synced(path, by)
        .and_then(|_| rename(by, path))
        .inspect_err(|_| {
            let _ = remove_file(by);
        })?;
    Ok(true)
}

/// The length of a file of the directory's own. What is no regular file --
/// a link, a pipe -- has none, as it has no open (`store_open`): a pipe's
/// reads as zero, which in a run's place said that it held nothing.
fn len_plain(path: &Path) -> Result<u64> {
    let m = std::fs::symlink_metadata(path)?;
    if !m.is_file() {
        return Err(crate::bytes::not_of_a_store(path, "no regular file"));
    }
    Ok(m.len())
}

/// The temp names a crash left in a store's directory, removed: `temps`, of
/// its listing, and those no listing of a store under a cipher has
/// (`Vault::sweep_temps`). One that stays is left to the next
/// open.
pub(crate) fn remove_temps<'a>(dir: &Path, temps: impl Iterator<Item = &'a String>) -> Result<()> {
    for name in temps {
        let _ = remove_file(dir.join(name));
    }
    #[cfg(feature = "cipher")]
    if let Some(v) = under(dir) {
        return v.sweep_temps();
    }
    Ok(())
}

/// The names of the files in a store's directory, as `std::fs::read_dir`
/// lists them.
pub(crate) fn names(dir: impl AsRef<Path>) -> Result<Vec<String>> {
    let dir = dir.as_ref();
    named(names_in(dir), "listing", dir)
}

#[inline(always)]
fn names_in(dir: &Path) -> Result<Vec<String>> {
    match under(dir) {
        Some(v) => v.names(),
        None => {
            let mut out = Vec::new();
            for entry in std::fs::read_dir(dir)? {
                out.push(entry?.file_name().to_string_lossy().into_owned());
            }
            // A store kept in one file: the names its table holds beside
            // the directory's own.
            if let Some(o) = one_under(dir) {
                out.extend(o.names());
            }
            Ok(out)
        }
    }
}

/// The entries of a store's directory made durable. A failure leaves the mark
/// that says so (`DIR_LOST_MARK`): the names it was for read as there until the
/// machine stops, a sync asked again answers `Ok` over them, and the next open
/// makes each anew.
pub(crate) fn sync_dir(dir: impl AsRef<Path>) -> Result<()> {
    let dir = dir.as_ref();
    sync_dir_alone(dir).inspect_err(|_| mark_dir_lost(dir))
}

/// `sync_dir` with no mark for a failure, for a directory no open is to come
/// to as a store: `tests/source.rs` lists who asks for it and why
/// (`UNMARKED_DIR_SYNCS`). An fsync, recorded once it has returned, where
/// `trace_io` is on.
pub(crate) fn sync_dir_alone(dir: impl AsRef<Path>) -> Result<()> {
    door_waits("syncs a directory");
    let dir = dir.as_ref();
    let at = under(dir).map_or(dir.to_path_buf(), |v| v.real().to_path_buf());
    let d = named(OsFile::open(&at), "opening", &at)?;
    os_sync_all(&d).map_err(|e| said(dir_sync_failed(e), "syncing", &at))?;
    if IO_SEAMS.load(Ordering::Relaxed) & SEAM_TRACE != 0 {
        io_trace("sync_dir", dir);
    }
    Ok(())
}

/// The name of a directory this process just made made durable where the
/// one it is in may not be read, `refused` that directory's error: a sync of
/// the whole filesystem, through a handle on the directory made. Linux
/// alone has one that waits and answers; anywhere else the error stands.
#[cold]
#[inline(never)]
pub(crate) fn sync_made(made: &Path, refused: Error) -> Result<()> {
    door_waits("syncs a filesystem");
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let d = named(OsFile::open(made), "opening", made)?;
        // SAFETY: a call on a descriptor held here, and no memory of ours.
        if unsafe { libc::syncfs(d.as_raw_fd()) } != 0 {
            let e = sync_failed(Error::last_os_error());
            return Err(said(e, "syncing the filesystem of", made));
        }
        if IO_SEAMS.load(Ordering::Relaxed) & SEAM_TRACE != 0 {
            io_trace("syncfs", made);
        }
        let _ = refused;
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = made;
        Err(refused)
    }
}

/// A file's bytes made durable: an fsync of the file, opened for it. The
/// open's, for a range's note, before the run it stands for is removed.
pub(crate) fn sync_file(path: impl AsRef<Path>) -> Result<()> {
    door("syncs a file");
    let path = path.as_ref();
    open(path)?.sync_all().map_err(sync_failed)?;
    if IO_SEAMS.load(Ordering::Relaxed) & SEAM_TRACE != 0 {
        io_trace("sync_file", path);
    }
    Ok(())
}

/// A directory's fsyncs through one description of it, held by one party
/// that makes names in the directory and syncs them -- the writer, the
/// segment work, a merge -- from before its first name. Linux keeps a
/// writeback error on the directory's inode and reports it once to each
/// description that was open when it was recorded: a description opened
/// after another party's fsync had reported it answers `Ok`, over names
/// that failed sync was to make durable and that no fsync will write
/// again. Measured so on this fleet's kernel, a directory of new entries
/// on ext4 without a journal over a device that refused the writes: a
/// held description reported `EIO` after a second one had, and one opened
/// after answered `Ok`. So a sync of the store's directory, whoever's, is
/// made through a description its party held before anything it is to
/// cover, and each party hears of every failure since.
pub(crate) struct HeldDir {
    /// The directory as the engine names it, which `trace_io` records
    /// under.
    dir: PathBuf,
    os: OsFile,
    /// The inode, and the last of a test's marks on it this party heard
    /// of (`mark_failed_dir`).
    key: (u64, u64),
    heard: u64,
}

/// `dir` held for its fsyncs (`HeldDir`), the real directory where the
/// store is kept under a cipher.
pub(crate) fn hold_dir(dir: impl AsRef<Path>) -> Result<HeldDir> {
    let dir = dir.as_ref();
    let os = match under(dir) {
        Some(v) => OsFile::open(v.real()),
        None => OsFile::open(dir),
    };
    let os = named(os, "opening", dir)?;
    let key = inode_key(&os.metadata()?);
    Ok(HeldDir {
        dir: dir.to_path_buf(),
        os,
        key,
        heard: mark_at(key),
    })
}

impl HeldDir {
    /// The directory's entries made durable: `sync_dir`, through this
    /// party's description, its mark for a failure as well.
    #[inline]
    pub(crate) fn sync(&mut self) -> Result<()> {
        self.sync_unmarked()
            .inspect_err(|_| mark_dir_lost(&self.dir))
    }

    /// `sync` with no mark for a failure, which the caller answers with a
    /// guard for each name it was for (`Db::dir_barrier`).
    #[inline]
    pub(crate) fn sync_unmarked(&mut self) -> Result<()> {
        door_waits("syncs a directory");
        let seams = IO_SEAMS.load(Ordering::Relaxed);
        if seams != 0 {
            return self
                .sync_seamed(seams)
                .map_err(|e| said(sync_failed(e), "syncing", &self.dir));
        }
        os_sync_all(&self.os).map_err(|e| said(dir_sync_failed(e), "syncing", &self.dir))
    }

    /// A test's: this party's `sync` of the directory failed in a real
    /// one's place, with what a real one leaves.
    #[cold]
    pub(crate) fn failed_here(&mut self) {
        self.failed_unmarked();
        mark_dir_lost(&self.dir);
    }

    /// `failed_here` of a `sync_unmarked`: marked as the kernel would have
    /// recorded it (`MARKS`) and heard by this party, which reported it.
    #[cold]
    pub(crate) fn failed_unmarked(&mut self) {
        mark_key(self.key);
        self.heard = mark_at(self.key);
    }

    /// `sync` with a test's seam set: the fsync recorded where `trace_io`
    /// is on, and a failure another party's fsync was made to report since
    /// this party last heard (`mark_failed_dir`), reported here once as the
    /// kernel reports a recorded error to each description.
    #[cold]
    #[inline(never)]
    fn sync_seamed(&mut self, seams: u8) -> Result<()> {
        self.os.sync_all()?;
        if seams & SEAM_TRACE != 0 {
            io_trace("sync_dir", &self.dir);
        }
        heard(self.key, &mut self.heard, "directory")
    }
}

/// A file's writeback errors heard through a description of its own, held
/// by the party that will sync it from before anything it is to cover was
/// written, for the reason `HeldDir` gives: a description opened after
/// another's sync had reported an error answers `Ok` over the pages that
/// sync failed to write, which a description held from before reports.
/// The writer's watch on a run of ordered ingest (`Db::loose_runs`), whose
/// file its seal syncs on another thread through the run's own writer.
pub(crate) struct Watch {
    f: File,
    /// The last of a test's marks on the file this watch heard of: the
    /// mark standing at its open, read only where a test has marked some
    /// inode (`SEAM_MARK`), so a watch opened with none costs its open
    /// alone and hears of every mark made after.
    heard: u64,
}

/// A watch (`Watch`) on the file at `path`.
#[inline(never)]
pub(crate) fn watch(path: impl AsRef<Path>) -> Result<Watch> {
    let f = open(path)?;
    let heard = if IO_SEAMS.load(Ordering::Relaxed) & SEAM_MARK != 0 {
        mark_at(file_key(&f)?)
    } else {
        0
    };
    Ok(Watch { f, heard })
}

impl Watch {
    /// `File::sync_data`, through the watch's description.
    #[inline]
    pub(crate) fn sync_data(&mut self) -> Result<()> {
        self.f.sync_data()?;
        if IO_SEAMS.load(Ordering::Relaxed) & SEAM_MARK != 0 {
            return heard(file_key(&self.f)?, &mut self.heard, "file").map_err(sync_failed);
        }
        Ok(())
    }

    /// The watched file's inode number.
    pub(crate) fn ino(&self) -> Result<u64> {
        self.f.ino()
    }

    /// A test's: a sync through this watch failed in a real one's place,
    /// marked as the kernel would have recorded it (`mark_failed`) and
    /// taken as told to this description, which the failure was made
    /// through: every other description opened before hears it once.
    #[cold]
    pub(crate) fn mark_failed_here(&mut self) {
        mark_failed(&self.f);
        if let Ok(key) = file_key(&self.f) {
            self.heard = self.heard.max(mark_at(key));
        }
    }
}

/// A test's stand-in for the kernel's record of a writeback error: a sync
/// failed in a test's place of a real one leaves on its inode what a real
/// failure leaves, so that every `HeldDir` and `Watch` of the inode opened
/// before it reports it once at its next sync and none opened after does.
/// By inode, as the kernel keeps it: a run's temp name and the segment
/// name linked to it are one file, and every file of a store kept in one
/// file is the data file. Each mark is a number past every mark before.
static MARKS: Mutex<Vec<((u64, u64), u64)>> = Mutex::new(Vec::new());
static MARK_SEQ: AtomicU64 = AtomicU64::new(0);

fn inode_key(m: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (m.dev(), m.ino())
}

fn file_key(f: &File) -> Result<(u64, u64)> {
    let m = match f.kept() {
        Kept::Os(o) => o.metadata()?,
        Kept::Ext(x) => x.data_metadata()?,
    };
    Ok(inode_key(&m))
}

/// The latest mark on `key`, or none.
fn mark_at(key: (u64, u64)) -> u64 {
    if IO_SEAMS.load(Ordering::Relaxed) & SEAM_MARK == 0 {
        return 0;
    }
    let marks = MARKS.lock().unwrap_or_else(|e| e.into_inner());
    marks
        .iter()
        .find(|(k, _)| *k == key)
        .map_or(0, |(_, at)| *at)
}

fn mark_key(key: (u64, u64)) {
    let at = MARK_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let mut marks = MARKS.lock().unwrap_or_else(|e| e.into_inner());
    match marks.iter_mut().find(|(k, _)| *k == key) {
        Some(m) => m.1 = at,
        None => marks.push((key, at)),
    }
    IO_SEAMS.fetch_or(SEAM_MARK, Ordering::Relaxed);
}

/// A failed sync or barrier, as whoever hears it is told: a write the
/// device may not hold, which the store keeps until it is reopened
/// (`Db::lost`), told apart from a failed write whose bytes are put back
/// or dropped, which is answered once. Every sync and barrier this module
/// and `onefile` make answers its failure so marked, a test's in a real
/// one's place included, and a caller that rewords an error it may carry
/// keeps the mark (`context`).
#[derive(Debug)]
pub(crate) struct SyncFailed(Error);

impl std::fmt::Display for SyncFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for SyncFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// A step's failure as the library words it (`context`, `damaged`,
/// `reworded`, `copied`): the step's words, and the error the step met as the source,
/// so a caller reaches the error the device answered -- its kind and its
/// raw code -- through `source()`, as the words show it.
#[derive(Debug)]
struct Step {
    words: String,
    cause: Error,
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.words)
    }
}

impl std::error::Error for Step {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// `words` over `cause`, of `kind`, and marked a failed sync where
/// `marked` (`SyncFailed`): the one shape every rewording makes.
fn stepped(kind: ErrorKind, words: String, cause: Error, marked: bool) -> Error {
    let e = Error::new(kind, Step { words, cause });
    if marked {
        Error::new(kind, SyncFailed(e))
    } else {
        e
    }
}

/// `e`, the failure of a sync or a barrier, marked as one (`SyncFailed`):
/// of its kind, in its own words.
#[cold]
#[inline(never)]
pub(crate) fn sync_failed(e: Error) -> Error {
    if is_sync_failure(&e) {
        return e;
    }
    Error::new(e.kind(), SyncFailed(e))
}

/// `sync_failed` of a directory's fsync, which a filesystem or a filter may
/// have none of (`wanted`).
#[cold]
#[inline(never)]
fn dir_sync_failed(e: Error) -> Error {
    sync_failed(wanted(e, DIR_SYNCS))
}

/// What a store makes its files durable by, in the words of `wanted`.
pub(crate) const SYNCS: &str = "a sync of its files (fsync and fdatasync)";
/// The same of its names.
const DIR_SYNCS: &str = "a sync of its directory (fsync)";

/// A shared mapping of a file made, or its refusal in the words that say
/// what a store reads its files through (`wanted`).
#[inline]
pub(crate) fn mapped<T>(made: Result<T>) -> Result<T> {
    made.map_err(|e| wanted(e, MAPS))
}

/// What a store reads its files through, in the words of `wanted`.
const MAPS: &str = "shared mappings of its files (mmap)";

/// The refusal `e` of a mapping of `file` in the words of `mapped`: a
/// directory standing where a file was is refused in the system's own,
/// since it says nothing of what is served here.
#[cold]
#[inline(never)]
pub(crate) fn unmapped(file: &OsFile, e: Error) -> Error {
    if file.metadata().is_ok_and(|m| m.is_dir()) {
        return e;
    }
    wanted(e, MAPS)
}

/// Whether `e` is a failed sync or barrier (`SyncFailed`).
pub(crate) fn is_sync_failure(e: &Error) -> bool {
    e.get_ref().is_some_and(|r| r.is::<SyncFailed>())
}

/// `e` as the device answered it, its mark (`SyncFailed`) taken off: the
/// failure of a sync of files the store does not keep -- a checkpoint's,
/// in a directory of the caller's -- which loses nothing of the store and
/// is answered once, never kept.
#[cold]
#[inline(never)]
pub(crate) fn unmarked(e: Error) -> Error {
    if !is_sync_failure(&e) {
        return e;
    }
    match e.into_inner().map(|b| b.downcast::<SyncFailed>()) {
        Some(Ok(s)) => s.0,
        Some(Err(b)) => Error::other(b),
        None => Error::other("a marked sync failure with no error inside it"),
    }
}

/// `r`, whose error, where the system answered it, says what was being done
/// and to which file (`said`): what every call of the door on a file by its
/// path returns through, so that no caller of it answers "No space left on
/// device" alone. Each call's body (`open_at` and its like) is compiled into
/// the one function that calls it, so a call of the door is one function
/// still.
#[inline(always)]
fn named<T>(r: Result<T>, doing: &'static str, path: &Path) -> Result<T> {
    match r {
        Ok(v) => Ok(v),
        Err(e) => Err(said(e, doing, path)),
    }
}

/// `e` as `doing path: e`, its kind, its source and its mark kept
/// (`context`), where the system answered it and no call under this one has
/// said so already; the library's own words as they came. The path is where
/// the file lies: under a cipher the store's own directory and the file's
/// label (`label`), since the engine's names carry keys.
#[cold]
#[inline(never)]
pub(crate) fn said(e: Error, doing: &str, path: &Path) -> Error {
    if !crate::error::wants_file(&e) {
        return e;
    }
    let at = match behind(path) {
        Behind::Fitted(p) => p,
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => v.real().join(name),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => {
            let of = label(&name, v.files().get(&name).and_then(|e| e.disk.as_ref()));
            v.real().join(of)
        }
        _ => match under(path) {
            Some(v) => v.real().to_path_buf(),
            None => path.to_path_buf(),
        },
    };
    with_file(e, format!("{doing} {}", at.display()))
}

/// `said` of a call on an open file, which carries no path: the name the
/// system has for the descriptor, asked for here alone.
#[cold]
#[inline(never)]
fn said_of(e: Error, doing: &str, f: &OsFile) -> Error {
    if !crate::error::wants_file(&e) {
        return e;
    }
    let at = match path_of(f) {
        Some(p) => format!("{doing} {}", p.display()),
        None => format!("{doing} a file of the store in memory"),
    };
    with_file(e, at)
}

/// `e`, which wants it, with the file: a failed sync's mark kept outermost.
fn with_file(e: Error, at: String) -> Error {
    let (kind, marked) = (e.kind(), is_sync_failure(&e));
    let e = crate::error::of_file(e, at);
    if marked {
        Error::new(kind, SyncFailed(e))
    } else {
        e
    }
}

/// The path the system has for an open file; none for a memory file, which
/// has none.
fn path_of(f: &OsFile) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "linux")]
    {
        let p = std::fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd())).ok()?;
        (!p.starts_with("/memfd:supdb (deleted)")).then_some(p)
    }
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut buf = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: an open descriptor and `PATH_MAX` bytes of ours, which is
        // what the call writes at the most, a NUL at the end of them.
        if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } != 0 {
            return None;
        }
        buf.truncate(buf.iter().position(|&b| b == 0)?);
        Some(std::ffi::OsString::from_vec(buf).into())
    }
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    {
        let _ = f.as_raw_fd();
        None
    }
}

/// `e` reworded as `what: e`: of `e`'s kind, `e` its source, and marked
/// a failed sync where `e` is (`SyncFailed`). With `damaged`, `reworded`
/// and `copied`, the ways the library words an error from a caught one
/// (`tests/source.rs`), each through `stepped`.
#[cold]
#[inline(never)]
pub(crate) fn context(e: Error, what: &str) -> Error {
    let (kind, marked) = (e.kind(), is_sync_failure(&e));
    stepped(kind, format!("{what}: {e}"), e, marked)
}

/// `e` reworded as `what: e` and read as damage of the store
/// (`ErrorKind::InvalidData`), `e` its source and marked a failed sync
/// where `e` is: a file the store's own record names and the directory
/// does not hold.
#[cold]
#[inline(never)]
pub(crate) fn damaged(e: Error, what: &str) -> Error {
    let marked = is_sync_failure(&e);
    stepped(ErrorKind::InvalidData, format!("{what}: {e}"), e, marked)
}

/// `e` in `words`, which show it otherwise than `context` does: of `e`'s
/// kind, a copy of `e` its source (`copied`), and marked a failed sync where
/// `e` is (`SyncFailed`).
#[cold]
#[inline(never)]
pub(crate) fn reworded(e: &Error, words: String) -> Error {
    stepped(e.kind(), words, copied(e), is_sync_failure(e))
}

/// A copy of `e`, which `io::Error` does not make: its kind and its words,
/// and the raw code under it as its source where it has one, unmarked --
/// a kept answer given again (`Db::lost`) or the cause of a rewording.
#[cold]
#[inline(never)]
pub(crate) fn copied(e: &Error) -> Error {
    match crate::error::raw_code(e) {
        Some(c) => stepped(e.kind(), e.to_string(), Error::from_raw_os_error(c), false),
        None => Error::new(e.kind(), e.to_string()),
    }
}

/// The failure of a mark on `key` this party has not heard of, once.
fn heard(key: (u64, u64), last: &mut u64, what: &str) -> Result<()> {
    let at = mark_at(key);
    if at > *last {
        *last = at;
        return Err(Error::other(format!(
            "a sync of this {what} failed through another description (a test's mark)"
        )));
    }
    Ok(())
}

/// A test's: a sync of `f`'s file failed in a real one's place, marked as
/// the kernel would have recorded it, and reported to `f`'s own
/// description, which the failure was made through: by the inode
/// (`MARKS`), and for a file of a store's data file by the data file's own
/// count, which its files' descriptions hear (`onefile::ExtFile::mark_failed`).
#[cold]
pub(crate) fn mark_failed(f: &File) {
    if let Ok(key) = file_key(f) {
        mark_key(key);
    }
    if let Kept::Ext(x) = f.kept() {
        x.mark_failed();
    }
}

/// A test's: a sync of the directory failed in a real one's place, marked
/// as the kernel would have recorded it (`MARKS`).
#[cfg(feature = "cipher")]
#[cfg(all(test, target_os = "linux"))]
#[cold]
pub(crate) fn mark_failed_dir(dir: &Path) {
    let real = match under(dir) {
        Some(v) => v.real().clone(),
        None => dir.to_path_buf(),
    };
    if let Ok(m) = std::fs::metadata(real) {
        mark_key(inode_key(&m));
    }
}

/// A test's seams, process-wide: whether directory fsyncs, the open's file
/// fsyncs (`sync_file`, `sync_slot`) and slot opens are recorded
/// (`SEAM_TRACE`, `trace_io`), and whether a failed sync has been marked
/// on some inode (`SEAM_MARK`, `MARKS`); read beside the syscall each
/// makes, one load whatever is set.
static IO_SEAMS: AtomicU8 = AtomicU8::new(0);
const SEAM_TRACE: u8 = 1;
const SEAM_MARK: u8 = 2;

/// A test's: the directories `trace_io` records for, each with what was
/// recorded for it in order -- the calls, and beside them the descriptors
/// `note_file` saw -- so a record holds only the calls on a directory a
/// test is reading, and goes when that test says it has read.
type IoRecord = (
    PathBuf,
    Vec<(&'static str, PathBuf)>,
    Vec<(&'static str, PathBuf, i32, u64)>,
);
static IO_TRACE: Mutex<Vec<IoRecord>> = Mutex::new(Vec::new());

/// A test's: `what` of the file at `path` recorded in the trace where it
/// is on (`trace_io`), by the file's path in the filesystem; one load
/// otherwise. For the open's own reads -- a manifest slot opened to be
/// read (`read_slot`), a named segment looked for (`on_device`), a segment
/// mapped to hold an unnamed one's key (`open_holder`), a log file
/// replayed (`replay`) -- which a test counts.
pub(crate) fn note(what: &'static str, path: impl AsRef<Path>) {
    if IO_SEAMS.load(Ordering::Relaxed) & SEAM_TRACE != 0 {
        io_trace(what, &real(path));
    }
}

/// A test's: `what` of the file at `path` recorded as `note` records it,
/// and beside it in a record of its own which descriptor it was made
/// through -- the descriptor's number and its open file description's
/// offset, which a second open of the same file does not share -- so a
/// test can hold two calls to one descriptor: a slot file read
/// (`read_slot`, once its bytes are read) and the fdatasync that makes it
/// durable (`sync_slot`). One load where tracing is off.
pub(crate) fn note_file(what: &'static str, path: impl AsRef<Path>, f: &File) {
    if IO_SEAMS.load(Ordering::Relaxed) & SEAM_TRACE != 0 {
        use std::io::Seek;
        use std::os::fd::AsRawFd;
        let path = real(path);
        let (fd, at) = match f.kept() {
            Kept::Os(o) => (
                o.as_raw_fd(),
                (&mut &*o).stream_position().unwrap_or(u64::MAX),
            ),
            Kept::Ext(x) => (x.description().as_raw_fd(), u64::MAX),
        };
        io_trace(what, &path);
        for r in IO_TRACE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter_mut()
            .filter(|r| path.starts_with(&r.0))
        {
            r.2.push((what, path.clone(), fd, at));
        }
    }
}

/// A test's: what `note_file` recorded beside the trace for `dir`, in
/// order: the call, the file's path in the filesystem, the descriptor's
/// number and its offset.
#[cfg(feature = "testing")]
pub(crate) fn traced_descriptors(dir: &Path) -> Vec<(&'static str, PathBuf, i32, u64)> {
    IO_TRACE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|r| r.0 == dir)
        .map(|r| r.2.clone())
        .unwrap_or_default()
}

/// Whether the trace is on for any directory (`trace_io`): one load.
#[inline]
fn tracing() -> bool {
    IO_SEAMS.load(Ordering::Relaxed) & SEAM_TRACE != 0
}

/// A test's: an fdatasync of the file at `path` that returned, covering
/// `len` bytes, recorded beside the trace as `note_file` records a
/// descriptor -- `fdatasync`, the path, no descriptor, and the length in
/// the offset's place -- and in the trace itself.
#[cold]
fn note_synced(path: &Path, len: u64) {
    let path = real(path);
    io_trace("fdatasync", &path);
    for r in IO_TRACE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter_mut()
        .filter(|r| path.starts_with(&r.0))
    {
        r.2.push(("fdatasync", path.clone(), -1, len));
    }
}

fn io_trace(what: &'static str, path: &Path) {
    for r in IO_TRACE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter_mut()
        .filter(|r| path.starts_with(&r.0))
    {
        r.1.push((what, path.to_path_buf()));
    }
}

/// A test's: with `on`, record from now for `dir` -- the directory itself
/// and every file under it -- every directory fsync that returned, every
/// file fsync through `sync_file` or `sync_slot` that returned, every
/// open of a manifest slot for writing and the open's own reads (`note`),
/// each by the file's path in the filesystem (`real`), in the order they
/// were made; the record for `dir` so far. Off, the record for `dir`
/// returned and dropped, and nothing more recorded for it; nothing is
/// recorded once no directory is asked for. Each record holds the calls
/// on one test's directory between that test's first ask and its last.
#[cfg(feature = "testing")]
pub(crate) fn trace_io(dir: &Path, on: bool) -> Vec<(&'static str, PathBuf)> {
    let mut all = IO_TRACE.lock().unwrap_or_else(|e| e.into_inner());
    let at = all.iter().position(|r| r.0 == dir);
    let out = match (at, on) {
        (Some(i), true) => all[i].1.clone(),
        (Some(i), false) => all.swap_remove(i).1,
        (None, true) => {
            all.push((dir.to_path_buf(), Vec::new(), Vec::new()));
            Vec::new()
        }
        (None, false) => Vec::new(),
    };
    if all.is_empty() {
        IO_SEAMS.fetch_and(!SEAM_TRACE, Ordering::Relaxed);
    } else {
        IO_SEAMS.fetch_or(SEAM_TRACE, Ordering::Relaxed);
    }
    out
}

/// Where in the filesystem a file the engine names lies: the path itself,
/// or for a store under a cipher the file's path in the store's own
/// directory, which only the log and the manifest have -- a kept file's
/// plaintext is nowhere in the filesystem, and the path answered for one
/// is where nothing is.
pub(crate) fn real(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    match behind(path) {
        Behind::Fitted(p) => p,
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => v.real().join(name),
        _ => path.to_path_buf(),
    }
}

/// The segments in `pairs`, each with its ordered index's name, made
/// durable where their fsync is not what makes them so: for a store under
/// a cipher, their envelopes written and synced now (`Vault::persist`),
/// on the thread that would have paid the fsync. Nothing for a plain
/// store, whose caller's fsync is the whole of it: `pairs` is asked for
/// only under a cipher, so a plain store makes no list of them.
pub(crate) fn persist(
    dir: impl AsRef<Path>,
    pairs: impl FnOnce() -> Vec<(String, Option<String>)>,
) -> Result<()> {
    match under(dir.as_ref()) {
        Some(v) => v.persist(&pairs(), false).map(|_| ()),
        None => Ok(()),
    }
}

/// `persist` for one segment a merge has just finished, by its name, with
/// its ordered index beside it; the directory's sync is left to the merge,
/// which makes it once at its end (`merge_dir_sync`): its own `persist` of
/// all its outputs finds the envelopes made and syncs nothing.
pub(crate) fn persist_one(dir: impl AsRef<Path>, seg: &str) -> Result<()> {
    match under(dir.as_ref()) {
        Some(v) => {
            let ord = crate::db::Db::ord_name_for(seg);
            v.persist_with(&[(seg.to_string(), ord)], false, false)
                .map(|_| ())
        }
        None => Ok(()),
    }
}

/// `seg`'s compact form, written as `form`, given its envelope beside the
/// segment's (`Vault::persist_form`), synced before it has its name: for a
/// store under a cipher, where a form file is otherwise a memory file the
/// store's cache can give nothing back of and the close loses. Nothing
/// for a plain store, whose form file is in its directory as it is
/// written.
///
/// `cold`, for a file the store is not to keep in memory, writes the
/// envelope back and drops it from the page cache, held to the kernel's
/// count (`File::drop_held`, whose seam `cold` is); what the drop came to,
/// nothing asked where `cold` is `None` or the store is plain.
pub(crate) fn persist_form(
    dir: impl AsRef<Path>,
    seg: &str,
    form: &str,
    cold: Option<&dyn Fn() -> bool>,
) -> Result<Dropped> {
    match under(dir.as_ref()) {
        Some(v) => v.persist_form(seg, form, cold).map(|(_, d)| d),
        None => Ok(Dropped::default()),
    }
}

/// The form file beside `seg` made known to the store as `form`, where a
/// store under a cipher holds one in its directory from an earlier open
/// (`Vault::companion`). Nothing for a plain store, whose form file is
/// found by its name.
pub(crate) fn companion(dir: impl AsRef<Path>, seg: &str, form: &str) {
    if let Some(v) = under(dir.as_ref()) {
        v.companion(seg, form);
    }
}

/// Whether `path` names a file a store under a cipher keeps: one that is
/// read through the store's cache by the piece and has no descriptor to
/// read it by, where a plain store's file, the log and the manifest have.
pub(crate) fn kept(path: impl AsRef<Path>) -> bool {
    matches!(locate(path.as_ref()), Some((_, name)) if !passes(&name))
}

/// Whether a store that is told what a file is to hold (`expect`) is in
/// `dir`: a store under a cipher, or one kept in one file. A caller that
/// would have to add its inputs up to say asks first, so a plain store
/// adds nothing up.
pub(crate) fn announces(dir: impl AsRef<Path>) -> bool {
    if none_held() {
        return false;
    }
    let dir = dir.as_ref();
    one_under(dir).is_some() || under(dir).is_some()
}

/// `Path::is_file` for a file of a store in the clear: its own file in its
/// directory, or a file of its data file. Never for a store under a
/// cipher, whose engine names a directory that is not there: the callers
/// are the controller's looks for a form file an earlier build left,
/// which under a cipher find none and read what they would have read off
/// the file from a sample (`zfile::file_facts`).
pub(crate) fn clear_file(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    match behind(path) {
        Behind::Fitted(p) => clear_file(p),
        Behind::Plain => path.is_file(),
        Behind::One(o, name) => o.holds(&name) || path.is_file(),
        #[cfg(feature = "cipher")]
        Behind::Vault(..) => false,
    }
}

/// `MmapBytes::open` for a file of a store in the clear, as `clear_file`
/// answers for one: its own file mapped, or its extent of the store's
/// data file. Refused for a store under a cipher, as the directory its
/// engine names refuses it.
pub(crate) fn map_clear(path: impl AsRef<Path>) -> Result<MmapBytes> {
    let path = path.as_ref();
    named(map_clear_at(path), "mapping", path)
}

#[inline(always)]
fn map_clear_at(path: &Path) -> Result<MmapBytes> {
    door("maps a file");
    match behind(path) {
        Behind::Fitted(p) => map_clear(p),
        Behind::Plain => MmapBytes::open_store(path),
        Behind::One(o, name) => match o.map(&name) {
            Some(m) => m,
            None => MmapBytes::open_store(path),
        },
        #[cfg(feature = "cipher")]
        Behind::Vault(..) => Err(Error::new(
            ErrorKind::NotFound,
            "a file of a store under a cipher mapped as it lies",
        )),
    }
}

/// The file mapped for reading, as `MmapBytes::open` maps it. A kept
/// file's mapping is a paged one (`pager::Paged`): address space the
/// file's length, of which a range is read by asking for it, under a pin
/// of the store's reader table or a hold (`hold`).
pub(crate) fn map(path: impl AsRef<Path>) -> Result<MmapBytes> {
    let path = path.as_ref();
    named(map_at(path), "mapping", path)
}

#[inline(always)]
fn map_at(path: &Path) -> Result<MmapBytes> {
    door("maps a file");
    match behind(path) {
        Behind::Fitted(p) => round(&p, |p| map(p)),
        Behind::Plain => MmapBytes::open_store(path),
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) if passes(&name) => {
            let path = v.real().join(name);
            MmapBytes::open_store(&path)
        }
        #[cfg(feature = "cipher")]
        Behind::Vault(v, name) => Ok(MmapBytes::paged(v.page_of(&name)?)),
        Behind::One(o, name) => match o.map(&name) {
            Some(m) => m,
            None => MmapBytes::open_store(path),
        },
    }
}

/// `map`, the file's bytes lent from a copy of them in memory until it is
/// said to be synced (`MmapBytes::open_store_copied`): a plain store's file
/// alone, and `map` of any other. Out of line, for the one landing that
/// publishes ahead of a sync.
#[cold]
#[inline(never)]
pub(crate) fn map_copied(path: &Path) -> Result<MmapBytes> {
    match behind(path) {
        Behind::Fitted(p) => round(&p, map_copied),
        Behind::Plain => {
            door("maps a file");
            named(MmapBytes::open_store_copied(path), "mapping", path)
        }
        _ => map(path),
    }
}

/// Whether `map_copied` lends `path` from memory: a file of a directory's
/// own, in the clear.
pub(crate) fn lends_copied(path: &Path) -> bool {
    matches!(behind(path), Behind::Plain | Behind::Fitted(_))
}

/// A file of the store in `dir` read once and in order under `hold`, beside
/// the store's cache (`pager::Stream`): a merge's input. A file with no
/// envelope yet is read through the cache, which holds it whole, and a
/// plain store's file is its mapping, as `map` answers.
#[cfg(not(feature = "cipher"))]
pub(crate) fn stream(_: impl AsRef<Path>, hold: &pager::Hold) -> Result<MmapBytes> {
    match *hold {}
}
#[cfg(feature = "cipher")]
pub(crate) fn stream(path: impl AsRef<Path>, hold: &pager::Hold) -> Result<MmapBytes> {
    let path = path.as_ref();
    if let Some((v, name)) = locate(path) {
        if !passes(&name) {
            if let Some(s) = v.stream_of(&name, hold)? {
                return Ok(MmapBytes::paged(s));
            }
        }
    }
    map(path)
}

/// Whether every file of the store in `dir` has read so far: the failure a
/// read of a store under a cipher met, if one has (`Pager::check`), and
/// nothing for a plain store, whose reads fail where they are made.
pub(crate) fn check(dir: impl AsRef<Path>) -> Result<()> {
    match under(dir.as_ref()) {
        Some(v) => v.pager().check(),
        None => Ok(()),
    }
}

/// A hold on the reads of the store in `dir` by this thread, for a thread
/// that reads the store's files with no slot of its reader table pinned:
/// nothing for a plain store, whose mappings are the kernel's to page.
pub(crate) fn hold(dir: impl AsRef<Path>) -> Option<pager::Hold> {
    under(dir.as_ref()).map(|v| v.pager().hold())
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod tests {
    use super::*;

    /// A file that may not be opened is refused in the system's own words:
    /// the words for a mapping (`unmapped`) are for the mapping's refusal.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_that_may_not_be_opened_is_not_told_as_a_mapping_refused() {
        use std::os::unix::fs::PermissionsExt;
        let p = crate::scratch::path("unread");
        std::fs::write(&p, b"bytes").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        // On a thread of its own, which the call is of: root reads any file
        // until its file calls are made as another user.
        let (at, q) = (p.clone(), p.clone());
        let e = std::thread::spawn(move || {
            // SAFETY: a call that takes a number and touches no memory.
            unsafe { libc::setfsuid(65_534) };
            assert!(std::fs::read(&at).is_err(), "premise: it may not be read");
            map(&q).err()
        })
        .join()
        .unwrap();
        std::fs::remove_file(&p).unwrap();
        let e = e.expect("mapped a file that may not be read");
        assert_eq!(crate::error::raw_code(&e), Some(libc::EACCES), "{e}");
        assert!(!e.to_string().contains(MAPS), "{e}");
    }

    /// `remove_emptied` takes the bytes of a file with one name, which a
    /// handle still open on it reads as gone, and leaves those of a file
    /// something else names too: a copy of the store made by links.
    #[test]
    fn a_file_removed_emptied_keeps_the_bytes_another_name_holds() {
        let p = crate::scratch::path("emptied");
        let kept = p.with_extension("kept");
        std::fs::write(&p, b"bytes").unwrap();
        let held = std::fs::File::open(&p).unwrap();
        remove_emptied(&p).unwrap();
        assert!(!p.exists());
        assert_eq!(held.metadata().unwrap().len(), 0, "one name: emptied");
        std::fs::write(&p, b"bytes").unwrap();
        std::fs::hard_link(&p, &kept).unwrap();
        remove_emptied(&p).unwrap();
        assert!(!p.exists());
        assert_eq!(std::fs::read(&kept).unwrap(), b"bytes", "another's");
        std::fs::remove_file(&kept).unwrap();
    }

    /// A name past what a directory takes stands there under its kind,
    /// id and sequence and a hash of the whole; a name within it stands
    /// as it is. Two long names of one segment are one name there exactly
    /// where their hashes collide, which is made here by a hash that
    /// answers every name alike, and never where the names' segments
    /// differ.
    #[test]
    fn a_long_name_stands_under_its_fields_and_a_hash_of_the_whole() {
        let short = "par-00000007-0000000000000042-6b30-6b31.sup";
        assert_eq!(fitted(short), short);
        let long = |id: u32, hi: u8| {
            format!(
                "par-{id:08}-0000000000000042-{}-{}.sup",
                "6b".repeat(120),
                hex2(hi)
            )
        };
        fn hex2(b: u8) -> String {
            format!("{b:02x}")
        }
        let (a, b) = (long(7, 1), long(7, 2));
        let fa = fitted(&a).into_owned();
        assert!(
            fa.len() < 64
                && fa.starts_with("par-00000007-0000000000000042-=")
                && fa.ends_with(".sup")
        );
        assert_ne!(fa, fitted(&b), "two names, two hashes");
        assert_eq!(fa, fitted(&a), "a function of the name");
        assert!(!one_name_by(&a, &b, name_hash), "no collision");
        assert!(one_name_by(&a, &b, |_| 9), "a collision built");
        assert!(!one_name_by(&a, &long(8, 1), |_| 9), "another segment's");
        assert!(
            !one_name_by(short, &b, |_| 9),
            "a name the directory takes whole"
        );
        assert!(!one_name_by(&a, short, |_| 9));
        // A guard stands beside the name the directory holds, so the open
        // that strips its suffix finds the file's.
        let dir = Path::new("/nowhere/a-store");
        let guard = guard_path(&dir.join(&a));
        assert_eq!(guard, dir.join(format!("{fa}{GUARD_SUFFIX}")));
        assert_eq!(
            guard_path(&dir.join(short)),
            dir.join(format!("{short}{GUARD_SUFFIX}"))
        );
    }
    #[cfg(feature = "cipher")]
    use crate::bytes::Bytes;

    /// A test's: the next `remove_file` of this path fails between its
    /// guard's unlink and its own, the state a crash between the two
    /// leaves. By path, so a test beside it removing its own files is not
    /// the one that fails.
    static FAIL_AFTER_UNGUARD: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

    /// The files whose guard was looked for past the count (`unguard`).
    pub(crate) static UNGUARDED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// A test's: the directories of the stores whose next segment envelope
    /// waits, just before it is written, until the test lets it go, each
    /// with whether one has got there. By directory, for the tests that
    /// gate a store beside one another: with one place for them all, the
    /// second to gate let the first one's envelope go.
    #[cfg(feature = "cipher")]
    static PERSIST_GATE: std::sync::Mutex<std::collections::BTreeMap<PathBuf, bool>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    #[cfg(feature = "cipher")]
    static PERSIST_GATE_MOVED: std::sync::Condvar = std::sync::Condvar::new();

    /// A test's: what is run as an envelope of the store at a directory is
    /// written and before its sync, handed the vault and the envelope's
    /// name; its error is the write's. One store at a time.
    #[cfg(feature = "cipher")]
    type EnvelopeHook = fn(&Vault, &str) -> Result<()>;
    #[cfg(feature = "cipher")]
    static ENVELOPE_HOOK: std::sync::Mutex<Option<(PathBuf, EnvelopeHook)>> =
        std::sync::Mutex::new(None);

    #[cfg(feature = "cipher")]
    pub(super) fn envelope_hook(v: &Vault, name: &str) -> Result<()> {
        let hook = ENVELOPE_HOOK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(real, _)| *real == v.real)
            .map(|(_, f)| *f);
        hook.map_or(Ok(()), |f| f(v, name))
    }

    /// The gate's wait, in the writer of a segment's envelope
    /// (`Vault::persist_with`): nothing for a store no test has gated.
    #[cfg(feature = "cipher")]
    pub(crate) fn persist_gate(real: &Path) {
        let mut g = PERSIST_GATE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(reached) = g.get_mut(real) else {
            return;
        };
        *reached = true;
        PERSIST_GATE_MOVED.notify_all();
        while g.contains_key(real) {
            g = PERSIST_GATE_MOVED
                .wait(g)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The store at `real` gated: its next segment envelope waits, until
    /// the guard goes. A guard and not a call to open it, so that a test
    /// that fails with a writer at the gate lets the writer go as it
    /// unwinds: the first version opened the gate by hand after its
    /// assertions, and a failed assertion left a merge standing there and
    /// the store's drop waiting for it, a test that hung where it should
    /// have failed.
    #[cfg(feature = "cipher")]
    pub(crate) fn gate_persists(real: &Path) -> PersistGate {
        let was = PERSIST_GATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(real.to_path_buf(), false);
        assert_eq!(was, None, "one gate of a store at a time");
        PersistGate(real.to_path_buf())
    }

    #[cfg(feature = "cipher")]
    pub(crate) struct PersistGate(PathBuf);

    #[cfg(feature = "cipher")]
    impl Drop for PersistGate {
        fn drop(&mut self) {
            open_persist_gate(&self.0);
        }
    }

    /// Whether an envelope of the gated store is waiting at the gate.
    #[cfg(feature = "cipher")]
    pub(crate) fn persist_gate_reached(real: &Path) -> bool {
        PERSIST_GATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(real)
            .is_some_and(|&reached| reached)
    }

    /// The gate opened for good: the waiting envelope and every one after.
    #[cfg(feature = "cipher")]
    fn open_persist_gate(real: &Path) {
        PERSIST_GATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(real);
        PERSIST_GATE_MOVED.notify_all();
    }

    /// Two stores gated beside one another are each let go by its own guard:
    /// an envelope of the first waits with the second gated after it, and
    /// goes with the second's gate still shut.
    #[cfg(feature = "cipher")]
    #[test]
    fn a_store_gated_beside_another_keeps_its_gate() {
        let (one, other) = (Path::new("/gated/one"), Path::new("/gated/other"));
        let first = gate_persists(one);
        let second = gate_persists(other);
        let through = std::thread::spawn(move || persist_gate(one));
        crate::bytes::wait_for("the envelope at its gate, or past it", || {
            persist_gate_reached(one) || through.is_finished()
        });
        assert!(persist_gate_reached(one), "let go by the other's gate");
        assert!(!persist_gate_reached(other));
        drop(first);
        through.join().unwrap();
        let through = std::thread::spawn(move || persist_gate(other));
        crate::bytes::wait_for("the other's at its own", || persist_gate_reached(other));
        drop(second);
        through.join().unwrap();
    }

    /// Directories to move aside, each once, as soon as a marker has its
    /// name in them (`write_marker`): from, and to.
    static MARKER_MOVES: Mutex<Vec<(PathBuf, PathBuf)>> = Mutex::new(Vec::new());

    pub(super) fn marker_named(dir: &Path) {
        let mut m = MARKER_MOVES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = m.iter().position(|(from, _)| from == dir) {
            let (from, to) = m.swap_remove(i);
            std::fs::rename(from, to).unwrap();
        }
    }

    /// Locks other descriptions hold on a directory, each given up as soon as
    /// an open of a store there has found it held (`lock_dir`).
    static DIR_LOCKS: Mutex<Vec<(PathBuf, OsFile)>> = Mutex::new(Vec::new());

    pub(super) fn dir_found_locked(dir: &Path) {
        let mut l = DIR_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = l.iter().position(|(d, _)| d == dir) {
            l.swap_remove(i).1.unlock().unwrap();
        }
    }

    /// An exclusive lock on the store's directory that is given up while an
    /// open waits for it, as a program that sweeps `/tmp` gives it up,
    /// refuses no open: the lock is had, and it is the store's from there on.
    #[test]
    fn an_open_waits_for_a_directory_another_program_reads_locked() {
        let d = dir("dir-swept");
        std::fs::create_dir_all(&d).unwrap();
        let sweeps = OsFile::open(&d).unwrap();
        sweeps.lock().unwrap();
        DIR_LOCKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((d.clone(), sweeps));
        let (_held, exclusive) = lock_dir(&d).unwrap().expect("a filesystem that locks it");
        assert!(exclusive, "taken for a shared one");
        let met = |(at, _): &(PathBuf, OsFile)| *at == d;
        let left = DIR_LOCKS.lock().unwrap().iter().any(met);
        assert!(!left, "premise: the open met the lock");
        let other = OsFile::open(&d).unwrap();
        assert!(other.try_lock().is_err(), "the lock is not the store's");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The sync of a marker's name goes through an open of the directory
    /// made before the name was: with the directory moved aside between the
    /// two, an open made after the rename finds none.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_markers_name_is_synced_through_an_open_from_before_it() {
        let real = dir("marker-open");
        drop(Vault::create(&real, &cipher(1)).unwrap());
        let aside = real.with_extension("aside");
        MARKER_MOVES
            .lock()
            .unwrap()
            .push((real.clone(), aside.clone()));
        rewrap(&real, &cipher(1), &cipher(2)).unwrap();
        assert!(!real.exists(), "the directory was not moved");
        std::fs::rename(&aside, &real).unwrap();
        assert_eq!(key_id(&real).unwrap(), Some(2));
        let _ = std::fs::remove_dir_all(&real);
    }

    /// Unlinks to fail: of the files in a directory whose names hold a
    /// word, so many of them.
    pub(crate) static UNLINK_FAILS: Mutex<Vec<(PathBuf, &str, usize)>> = Mutex::new(Vec::new());

    /// A test's failure of the unlink of `path` (`UNLINK_FAILS`).
    pub(crate) fn unlink_fails(path: &Path) -> Result<()> {
        let mut f = UNLINK_FAILS.lock().unwrap_or_else(|e| e.into_inner());
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        for (d, word, left) in f.iter_mut() {
            if *left > 0 && path.parent() == Some(d) && name.contains(*word) && path.exists() {
                *left -= 1;
                return Err(Error::other("a test's failure of an unlink"));
            }
        }
        Ok(())
    }

    /// What a test does at a removal between the guard's unlink and the
    /// file's, or once a guard's link is made.
    pub(crate) type GuardHook = Box<dyn FnOnce() + Send>;
    static AT_LINK: Mutex<Option<(PathBuf, GuardHook)>> = Mutex::new(None);
    pub(crate) static BETWEEN_UNLINKS: Mutex<Option<(PathBuf, GuardHook)>> = Mutex::new(None);

    fn take_hook(at: &Mutex<Option<(PathBuf, GuardHook)>>, path: &Path) -> Option<GuardHook> {
        let mut h = at.lock().unwrap_or_else(|e| e.into_inner());
        match &*h {
            Some((p, _)) if p == path => h.take().map(|(_, f)| f),
            _ => None,
        }
    }

    pub(crate) fn guard_linked(path: &Path) {
        if let Some(f) = take_hook(&AT_LINK, path) {
            f();
        }
    }

    /// Whether the removal of `path` is to stop here.
    pub(crate) fn between_unlinks(path: &Path) -> bool {
        if let Some(f) = take_hook(&BETWEEN_UNLINKS, path) {
            f();
        }
        let mut f = FAIL_AFTER_UNGUARD.lock().unwrap_or_else(|e| e.into_inner());
        if f.as_deref() == Some(path) {
            *f = None;
            return true;
        }
        false
    }

    /// A file removed, or renamed, by one thread as another guards it is
    /// left no guard, wherever the two cross: the removal whole between the
    /// guard's link and its end, and the guard whole between the removal's
    /// look for one and its unlink. A guard left behind gave the file its
    /// name back at the next open.
    #[test]
    fn a_file_removed_as_it_is_guarded_leaves_no_guard() {
        let d = std::env::temp_dir().join(format!("supdb-vault-guard-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for renamed in [false, true] {
            let f = d.join(format!("a-run-{renamed}"));
            let to = d.join(format!("renamed-{renamed}"));
            let go = {
                let (f, to) = (f.clone(), to.clone());
                move || match renamed {
                    true => rename(&f, &to),
                    false => remove_file(&f),
                }
            };
            // The removal beside the guard, from its link on.
            std::fs::write(&f, b"run").unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let beside = go.clone();
            let at = f.clone();
            *AT_LINK.lock().unwrap() = Some((
                f.clone(),
                Box::new(move || {
                    assert!(GUARDS.try_lock().is_err(), "the list is held at the link");
                    let h = std::thread::spawn(beside);
                    crate::bytes::wait_for("the removal through, or at the guards", || {
                        h.is_finished() || UNGUARDED.lock().unwrap().contains(&at)
                    });
                    tx.send(h).unwrap();
                }),
            ));
            assert!(matches!(guard(&f), Ok(Linked::Made)), "renamed {renamed}");
            rx.recv().unwrap().join().unwrap().unwrap();
            assert!(!f.exists(), "premise: the file has gone");
            assert!(
                !guard_path(&f).exists() && !guarded(&f),
                "renamed {renamed}: a guard whose file went at its link"
            );
            // The guard whole inside the removal.
            std::fs::write(&f, b"run").unwrap();
            let g = f.clone();
            *BETWEEN_UNLINKS.lock().unwrap() = Some((
                f.clone(),
                Box::new(move || assert!(matches!(guard(&g), Ok(Linked::Made)))),
            ));
            go().unwrap();
            assert!(
                BETWEEN_UNLINKS.lock().unwrap().is_none() && !f.exists(),
                "premise: guarded between, and gone"
            );
            assert!(
                !guard_path(&f).exists() && !guarded(&f),
                "renamed {renamed}: a guard made past the removal's look"
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A segment whose envelope, or the envelope of the form file beside it
    /// that no name of the store's holds, cannot be unlinked keeps its name,
    /// and the removal says so; asked again it takes both.
    #[cfg(feature = "cipher")]
    #[test]
    fn a_removal_that_cannot_unlink_an_envelope_keeps_the_name() {
        const HELD: &str = "par-1.sup";
        const BESIDE: &str = "zpg-1.zpg";
        for beside in [false, true] {
            let real = dir(&format!("keepname-{beside}"));
            let held = Vault::create(&real, &cipher(4)).unwrap();
            let (d, v) = (held.dir(), held.vault());
            put(&d.join(HELD), &b"a segment ".repeat(100));
            v.persist(&pair(HELD, None), false).unwrap();
            put(&d.join(BESIDE), &b"built over it ".repeat(100));
            assert!(v.persist_form(HELD, BESIDE, None).unwrap().0);
            let on_disk = |name: &str| v.files().get(name).unwrap().disk.clone().unwrap().name();
            let (own, z) = (on_disk(HELD), on_disk(BESIDE));
            // Held by no name, as one no open of the store attached is.
            v.files().remove(BESIDE);
            // Its own envelope's name is in the other's as well.
            if !beside {
                std::fs::remove_file(real.join(&z)).unwrap();
            }
            let word: &'static str = String::leak(if beside { z.clone() } else { own.clone() });
            UNLINK_FAILS.lock().unwrap().push((real.clone(), word, 1));
            assert!(remove_file(d.join(HELD)).is_err(), "beside {beside}");
            assert!(
                v.files().contains_key(HELD) && real.join(&own).exists(),
                "beside {beside}: forgotten, or taken without the other"
            );
            remove_file(d.join(HELD)).unwrap();
            assert!(!v.files().contains_key(HELD));
            assert!(!real.join(&own).exists() && !real.join(&z).exists());
            drop(held);
            let _ = std::fs::remove_dir_all(&real);
        }
    }

    /// A guard whose link fails is on no list.
    #[test]
    fn a_guard_that_is_not_made_is_not_kept() {
        let d = std::env::temp_dir().join(format!("supdb-vault-no-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("a-run");
        assert_eq!(guard(&f).err().unwrap().kind(), ErrorKind::NotFound);
        assert!(!guarded(&f));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A guarded file's removal unlinks the guard first: stopped between
    /// the two, the file stands with no guard, a name an open reads as it
    /// always did, and never a guard whose file has gone, which an open
    /// gives the name back to.
    #[test]
    fn a_guard_goes_before_its_file() {
        let d = std::env::temp_dir().join(format!("supdb-vault-unguard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("direct-00000007.tmp");
        std::fs::write(&f, b"run").unwrap();
        assert!(matches!(guard(&f), Ok(Linked::Made)));
        let g = guard_path(&f);
        assert!(
            g.exists() && guarded(&f),
            "premise: the file stands guarded"
        );
        *FAIL_AFTER_UNGUARD.lock().unwrap() = Some(f.clone());
        assert!(
            remove_file(&f).is_err(),
            "the removal stopped between its unlinks"
        );
        assert!(f.exists(), "the file stands");
        assert!(
            !g.exists() && !guarded(&f),
            "and its guard has gone before it"
        );
        remove_file(&f).unwrap();
        assert!(!f.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A cipher for the tests: a keystream and a tag that are functions of
    /// the key, the nonce, the associated data and the bytes, and nothing
    /// anybody should use.
    #[cfg(feature = "cipher")]
    struct Toy(u64);

    #[cfg(feature = "cipher")]
    fn mix(mut h: u64, bytes: &[u8]) -> u64 {
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        h ^ (h >> 29)
    }

    #[cfg(feature = "cipher")]
    impl Toy {
        #[cfg(feature = "cipher")]
        fn of(key: &[u8; KEY]) -> Toy {
            Toy(mix(0x9E37_79B9_7F4A_7C15, key))
        }
        #[cfg(feature = "cipher")]
        fn stream(&self, nonce: &[u8; NONCE], buf: &mut [u8]) {
            let mut s = mix(self.0 | 1, nonce);
            for b in buf {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                *b ^= s as u8;
            }
        }
        #[cfg(feature = "cipher")]
        fn tag(&self, nonce: &[u8; NONCE], aad: &[u8], body: &[u8]) -> [u8; TAG] {
            let a = mix(mix(mix(self.0, nonce), aad), body);
            let b = mix(a, &(aad.len() as u64).to_le_bytes());
            let mut t = [0u8; TAG];
            t[..8].copy_from_slice(&a.to_le_bytes());
            t[8..].copy_from_slice(&b.to_le_bytes());
            t
        }
    }

    #[cfg(feature = "cipher")]
    impl Aead for Toy {
        fn encrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8]) -> [u8; TAG] {
            self.stream(nonce, buf);
            self.tag(nonce, aad, buf)
        }
        fn decrypt(
            &self,
            nonce: &[u8; NONCE],
            aad: &[u8],
            buf: &mut [u8],
            tag: &[u8; TAG],
        ) -> bool {
            let ok = self.tag(nonce, aad, buf) == *tag;
            self.stream(nonce, buf);
            ok
        }
    }

    /// A store's cipher over the stand-in, for this module's tests and for
    /// the engine's own (`db::cipher_looks`).
    #[cfg(feature = "cipher")]
    pub(crate) fn cipher(key: u8) -> StoreCipher {
        StoreCipher::new(Toy::of(&[key; KEY]), Toy::of).key_id(u64::from(key))
    }

    /// The stand-in, changing a byte of each long chunk it decrypts while
    /// `LYING` is set: damage behind a tag that matches, which the file's own
    /// checks alone can refuse. For one test's stores at a time.
    #[cfg(feature = "cipher")]
    struct Lying(Toy);
    #[cfg(feature = "cipher")]
    pub(crate) static LYING: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    #[cfg(feature = "cipher")]
    impl Aead for Lying {
        fn encrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8]) -> [u8; TAG] {
            self.0.encrypt(nonce, aad, buf)
        }
        fn decrypt(
            &self,
            nonce: &[u8; NONCE],
            aad: &[u8],
            buf: &mut [u8],
            tag: &[u8; TAG],
        ) -> bool {
            let ok = self.0.decrypt(nonce, aad, buf, tag);
            if buf.len() > 1_000 && LYING.load(Ordering::Relaxed) {
                let at = buf.len() / 2;
                buf[at] ^= 0x5a;
            }
            ok
        }
    }

    /// `cipher` over the stand-in that lies.
    #[cfg(feature = "cipher")]
    pub(crate) fn lying_cipher(key: u8) -> StoreCipher {
        StoreCipher::new(Toy::of(&[key; KEY]), |k: &[u8; KEY]| Lying(Toy::of(k)))
            .key_id(u64::from(key))
    }

    fn dir(tag: &str) -> PathBuf {
        let d = crate::scratch::path(&format!("vault-{tag}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(feature = "cipher")]
    fn put(path: &Path, bytes: &[u8]) {
        create(path).unwrap().write_all(bytes).unwrap();
    }

    /// A range given back of a file whose rest a sync covered leaves the
    /// rest, dirty as it was, and none of its own: at a place inside a folio
    /// too, which the kernel keeps whole for an ask that ends in it (on a
    /// filesystem that makes any: the count of a bare ask says).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_range_is_given_back_whole_and_the_rest_left_where_it_can_be() {
        let d = dir("range-back");
        let p = d.join("f");
        const LEN: u64 = 6 << 20;
        // Written a page at a time, each its own folio, and dirty.
        let mut f = std::fs::File::create(&p).unwrap();
        for i in 0..(LEN / 4096) {
            use std::io::Write as _;
            f.write_all(&[i as u8; 4096]).unwrap();
        }
        let at = LEN - 3 * 4096;
        assert!(!drop_pages_but(&p, 4096, at + 5).unwrap(), "given back");
        let g = open(&p).unwrap();
        assert_eq!(g.cached_pages(at, 0), Some(0), "the range");
        assert_eq!(g.cached_pages(0, 4096), Some(0), "the head");
        let left = g.cached_pages(4096, at - 4096).unwrap();
        assert!(left * 4096 > LEN / 2, "the rest is left: {left} pages");
        // Written at once, in what folios the filesystem makes.
        for from in [LEN - 5 * 4096 + 9, LEN / 2 + 4096 * 3, 4096 * 2] {
            std::fs::write(&p, vec![7; LEN as usize]).unwrap();
            f = std::fs::File::open(&p).unwrap();
            f.sync_all().unwrap();
            assert!(
                !drop_pages_but(&p, 4096, from).unwrap(),
                "{from}: given back"
            );
            let g = open(&p).unwrap();
            assert_eq!(g.cached_pages(from - from % 4096, 0), Some(0), "{from}");
            assert_eq!(g.cached_pages(0, 4096), Some(0), "{from}: the head");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A file written again where it lies, as an open does off Linux, is
    /// synced behind that write.
    #[cfg(feature = "testing")]
    #[test]
    fn a_file_written_again_where_it_lies_is_synced_behind_it() {
        let d = dir("written-again");
        let p = d.join("kept");
        std::fs::write(&p, b"a slot").unwrap();
        let _ = trace_io(&d, true);
        written_again(&open(&p).unwrap(), &p).unwrap();
        let did = trace_io(&d, false);
        let syncs = did.iter().filter(|(w, q)| *w == "fdatasync" && *q == p);
        assert_eq!(syncs.count(), 1, "{did:?}");
        assert_eq!(std::fs::read(&p).unwrap(), b"a slot");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A file with a name the store did not give it is copied before it is
    /// written, and the file under the other name is as it was; one alone, or
    /// beside its guard, is written where it lies.
    #[test]
    fn a_file_with_another_name_is_copied_and_one_beside_its_guard_is_not() {
        use std::os::unix::fs::MetadataExt;
        let d = dir("unshared");
        let (p, by) = (d.join("written"), d.join("copy"));
        let ino = |p: &Path| std::fs::metadata(p).unwrap().ino();
        for (guard, other) in [(false, false), (true, false), (false, true), (true, true)] {
            std::fs::write(&p, b"a run").unwrap();
            let was = ino(&p);
            let kept = d.join("theirs");
            if other {
                std::fs::hard_link(&p, &kept).unwrap();
            }
            if guard {
                std::fs::hard_link(&p, guard_path(&p)).unwrap();
            }
            let time = std::fs::File::options().write(true).open(&p).unwrap();
            time.set_modified(std::time::UNIX_EPOCH).unwrap();
            let copied = made_again(&open(&p).unwrap(), &p, &by).unwrap();
            assert_eq!(copied, other, "{guard} {other}");
            assert_eq!(ino(&p) != was, other, "{guard} {other}");
            assert_eq!(std::fs::read(&p).unwrap(), b"a run");
            assert_eq!(guard_path(&p).exists(), guard, "the guard stands");
            assert!(!by.exists());
            if other {
                let m = std::fs::metadata(&kept).unwrap();
                assert_eq!((m.ino(), m.mtime()), (was, 0), "theirs was written");
            }
            for n in names(&d).unwrap() {
                std::fs::remove_file(d.join(n)).unwrap();
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A file whose pages something maps is copied to a new one for an open
    /// to trust, its bytes the same and nothing left beside it; and one on a
    /// filesystem that is memory, whose every page is held, is left as it is.
    /// Linux alone, whose count says what is held.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_held_file_is_made_anew_where_a_device_is_under_it_and_nowhere_else() {
        use std::os::unix::fs::MetadataExt;
        let shm = crate::scratch::path_in(std::path::Path::new("/dev/shm"), "vault-held");
        std::fs::create_dir_all(&shm).unwrap();
        for (d, device) in [(dir("held"), true), (shm, false)] {
            let p = d.join("held");
            let bytes: Vec<u8> = (0..COPY_STEP + 5000).map(|i| (i / 7) as u8).collect();
            std::fs::write(&p, &bytes).unwrap();
            let f = OsFile::open(&p).unwrap();
            let before = f.metadata().unwrap().ino();
            // SAFETY: a file of the test's own, which nothing writes while
            // it is mapped.
            let m = unsafe { memmap2::Mmap::map(&f) }.unwrap();
            assert_eq!(m[..], bytes[..], "premise: every page mapped");
            assert_eq!(drop_pages(&p).unwrap(), device, "{}", d.display());
            assert_eq!(std::fs::metadata(&p).unwrap().ino(), before);
            if device {
                assert!(copy_held(&p).unwrap());
            }
            let made = std::fs::metadata(&p).unwrap().ino() != before;
            assert_eq!(made, device, "{}", d.display());
            assert_eq!(std::fs::read(&p).unwrap(), bytes);
            assert_eq!(names(&d).unwrap(), ["held"]);
            drop(m);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    /// The door's looks for a file by its path find one a store's data
    /// file keeps (`onefile::One`): what the controller asks of a form
    /// file an earlier build left before it maps it, and what the forced
    /// builds ask before they build one (`is_file`, `clear_file`,
    /// `map_clear`).
    #[test]
    fn a_file_of_a_onefile_store_is_found_by_the_looks_by_path() {
        use crate::bytes::Bytes as _;
        let d = dir("one-looks");
        let one = One::create(&d).unwrap();
        let held = hold_one(one.clone());
        let data: Vec<u8> = (0..70_000u32).map(|i| (i * 31 + 7) as u8).collect();
        let f = one.make("kept").unwrap();
        f.write_all_at(&data, 0).unwrap();
        f.sync().unwrap();
        drop(f);
        let path = d.join("kept");
        assert!(!path.exists(), "no file of the directory's own");
        assert!(is_file(&path), "a file of the data file is there");
        assert!(clear_file(&path), "and is one of a store in the clear");
        let other = d.join("never");
        assert!(!is_file(&other) && !clear_file(&other));
        let m = map_clear(&path).unwrap();
        assert_eq!(m.slice_at(0, data.len()).unwrap(), &data[..]);
        drop(m);
        drop(held);
    }

    /// The kernel's count of why a file's pages stay (`File::cache_held`):
    /// a file of the disk's written and not synced holds them dirty or
    /// under writeback, none once its writeback is waited for; a memory
    /// file, which no writeback empties, holds none so, which a store
    /// under a cipher reads of its memory files. Nothing where the kernel
    /// has no such count.
    #[test]
    fn the_cache_held_counts_a_writeback_and_no_memory_files() {
        use std::io::Write as _;
        use std::os::fd::FromRawFd as _;
        let d = dir("cache-held");
        let p = d.join("f");
        std::fs::write(&p, vec![7u8; 64 << 10]).unwrap();
        let f = open(&p).unwrap();
        let Some(c) = f.cache_held(0, 0) else {
            eprintln!("no cachestat: nothing counted");
            return;
        };
        assert!(c.cached >= 1 && c.busy() >= 1, "written, unsynced: {c:?}");
        _ = f.written_back(0, 0).unwrap();
        let c = f.cache_held(0, 0).unwrap();
        assert!(c.cached >= 1 && c.busy() == 0, "written back: {c:?}");
        // SAFETY: a name the call copies, and flags of none.
        let fd = unsafe { libc::memfd_create(c"cache-held".as_ptr(), 0) };
        assert!(fd >= 0, "memfd_create: {}", Error::last_os_error());
        // SAFETY: a descriptor just made, owned by the file from here.
        let mut m = unsafe { OsFile::from_raw_fd(fd) };
        m.write_all(&[7u8; 64 << 10]).unwrap();
        let m = File::os(m);
        let c = m.cache_held(0, 0).unwrap();
        assert!(c.cached >= 1 && c.busy() == 0, "a memory file: {c:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The calling thread put in the scheduling class `policy`, as
    /// a form builder once put itself in the idle one.
    #[cfg(feature = "cipher")]
    #[cfg(debug_assertions)]
    fn set_policy(policy: libc::c_int) {
        // SAFETY: a parameter block owned here, for the calling thread.
        let r = unsafe {
            let param: libc::sched_param = std::mem::zeroed();
            libc::sched_setscheduler(0, policy, &param)
        };
        assert_eq!(r, 0, "sched_setscheduler: {}", Error::last_os_error());
        // SAFETY: a read of the calling thread's policy.
        assert_eq!(unsafe { libc::sched_getscheduler(0) }, policy);
    }

    /// The calling thread put in the idle I/O class, as a seal or a merge
    /// once put itself under `BackgroundIo` (`db::low_io_priority`).
    #[cfg(feature = "cipher")]
    #[cfg(debug_assertions)]
    fn set_io_idle() {
        // SAFETY: calls that take no pointer, on the calling thread's own
        // I/O priority (IOPRIO_WHO_PROCESS = 1, who = 0 is this thread).
        let (set, got) = unsafe {
            let set = libc::syscall(
                libc::SYS_ioprio_set,
                1 as libc::c_int,
                0 as libc::c_int,
                (3 << 13) as libc::c_int,
            );
            (
                set,
                libc::syscall(libc::SYS_ioprio_get, 1 as libc::c_int, 0 as libc::c_int),
            )
        };
        assert_eq!(set, 0, "ioprio_set: {}", Error::last_os_error());
        assert_eq!(got >> 13, 3);
    }

    /// A thread of the idle scheduling class, or of the idle I/O class,
    /// takes none of the locks a
    /// store's file operations take (`onefile::idle_class_refused`): the
    /// door's registry of stores in one file and of stores under a cipher,
    /// a vault's table of files and a data file's table, each refused at
    /// its taking by a path that takes it first, and each taken as before
    /// by a thread of the normal class. Under debug assertions, which the
    /// tests run with.
    #[cfg(debug_assertions)]
    #[test]
    #[cfg(feature = "cipher")]
    fn a_thread_of_the_idle_class_takes_none_of_the_doors_locks() {
        let real = dir("idle-vault");
        let held = Vault::create(&real, &cipher(5)).unwrap();
        let decoy = held.dir();
        let v = held.vault().clone();
        let d = dir("idle-one");
        let one = One::create(&d).unwrap();
        let one_held = hold_one(one.clone());
        type Take = Box<dyn FnOnce() + Send>;
        let takes = || -> Vec<(&'static str, Take)> {
            let (d, decoy, v, one) = (d.clone(), decoy.clone(), v.clone(), one.clone());
            vec![
                (
                    "the door's stores in one file",
                    Box::new(move || assert!(one_under(&d).is_some())),
                ),
                (
                    "the door's stores under a cipher",
                    Box::new(move || assert!(under(&decoy).is_some())),
                ),
                (
                    "a vault's table of files",
                    Box::new(move || drop(v.names().unwrap())),
                ),
                (
                    "a store's table of files in one data file",
                    Box::new(move || assert!(!one.holds("none"))),
                ),
            ]
        };
        // In the idle scheduling class, and then in the idle I/O class.
        for (cpu, class) in [(true, "idle scheduling class"), (false, "idle I/O class")] {
            for (what, take) in takes() {
                let r = std::thread::spawn(move || {
                    if cpu {
                        set_policy(libc::SCHED_IDLE);
                    } else {
                        set_io_idle();
                    }
                    take();
                })
                .join();
                let e = r.expect_err(what);
                let said = e
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default();
                assert!(
                    said.contains(&format!("{class} holds {what}")),
                    "{what}: {said}"
                );
            }
        }
        for (_, take) in takes() {
            std::thread::spawn(move || {
                set_policy(libc::SCHED_OTHER);
                take();
            })
            .join()
            .unwrap();
        }
        drop(one_held);
        drop(held);
        let _ = std::fs::remove_dir_all(&real);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(feature = "cipher")]
    fn pair(seg: &str, ord: Option<&str>) -> Vec<(String, Option<String>)> {
        vec![(seg.to_string(), ord.map(str::to_string))]
    }

    /// Every file in the directory, by name, with its bytes.
    #[cfg(feature = "cipher")]
    fn on_disk(real: &Path) -> Vec<(String, Vec<u8>)> {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(real)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        v.sort();
        v
    }

    #[cfg(feature = "cipher")]
    fn holds(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    /// A store under a cipher that a test crashed (`crash`) gives up its
    /// registration, so its directory is no store's in this process and
    /// opens again; and its table, where it is kept in one file, takes no
    /// write after it: a merge the forgotten store left running would
    /// write into room the store opened after it has given away.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_crashed_store_leaves_the_registry_and_its_table_takes_no_write() {
        let real = dir("crashed");
        let held = Vault::create(&real, &cipher(5)).unwrap();
        let d = held.dir();
        let one = One::create(&real).unwrap();
        held.vault().keep_in(one.clone());
        let f = one.make("a file of the store").unwrap();
        one.expect("a file of the store", 1 << 20);
        f.write_all_at(&[1u8; 1000], 0).unwrap();
        assert!(under(&d).is_some(), "the premise: registered");
        crash(&d);
        assert!(under(&d).is_none(), "the registration given up");
        let e = f.write_all_at(&[2u8; 1000], 1000).unwrap_err();
        assert!(e.to_string().contains("gone"), "{e}");
        drop(held);
        let _ = std::fs::remove_dir_all(&real);
    }

    /// A crash closes the memory files a store under a cipher holds, a
    /// run's that a writer's mapping holds as well as its name among them,
    /// as a dead process's descriptors are closed: no descriptor of the
    /// process stands over the file after it. The mapping made of it
    /// before reads on, since a mapping keeps its file and not the
    /// descriptor it was made through, and what is asked of the file
    /// through its description after answers an error.
    #[cfg(target_os = "linux")]
    #[test]
    #[cfg(feature = "cipher")]
    fn a_crash_closes_a_mapped_runs_memory_file_and_its_mapping_reads_on() {
        use std::os::unix::fs::MetadataExt;
        let real = dir("crashmapped");
        let held = Vault::create(&real, &cipher(5)).unwrap();
        let d = held.dir();
        let bytes: Vec<u8> = (0..20_000u32).map(|i| (i * 7 + 3) as u8).collect();
        let f = create(d.join("run-1.tmp")).unwrap();
        f.write_all_at(&bytes, 0).unwrap();
        let (file, mapped) = open_mapped(d.join("run-1.tmp")).unwrap();
        // SAFETY: nothing writes the file while this reads it.
        let map = unsafe {
            memmap2::MmapOptions::new()
                .len(bytes.len())
                .map(file.as_os().unwrap())
                .unwrap()
        };
        // The writer's handle and the descriptor the mapping was made
        // through, gone as a run's are once it is mapped: the memory file
        // is held by its name and the mapping's hold alone.
        drop((f, file));
        let mem = mapped
            .0
            .as_ref()
            .expect("a store under a cipher maps a memory file")
            .1
            .clone();
        let ino = mem.metadata().unwrap().ino();
        let over = || -> Vec<String> {
            std::fs::read_dir("/proc/self/fd")
                .unwrap()
                .flatten()
                .filter(|e| std::fs::metadata(e.path()).is_ok_and(|m| m.ino() == ino))
                .filter_map(|e| std::fs::read_link(e.path()).ok())
                .map(|p| p.to_string_lossy().into_owned())
                .filter(|p| p.starts_with("/memfd:"))
                .collect()
        };
        assert_eq!(over().len(), 1, "the premise: one descriptor over the file");
        crash(&d);
        assert!(
            over().is_empty(),
            "the crash left {:?} over the file",
            over()
        );
        assert_eq!(&map[..], &bytes[..], "the mapping reads on");
        let e = mem.metadata().unwrap_err();
        assert!(e.to_string().contains("its descriptor is closed"), "{e}");
        drop((map, mapped, mem));
        drop(held);
        let _ = std::fs::remove_dir_all(&real);
    }

    /// A form file's envelope is written beside its segment's where the
    /// segment stands under another name by then: a promotion links an
    /// ordered run's last partition under the name with its upper fence
    /// and unlinks the one its form file's build was handed
    /// (`Db::apply_promotion`), and the segment is found by the id and the
    /// covered sequence its two names share. Looked up by the old name,
    /// no envelope was written and the form file stayed a memory file,
    /// held whole by the cache with nothing it could give back. A segment
    /// under no name of the store, retired, still takes no form file, and
    /// a segment with the same id and another covered sequence is not its.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_form_file_finds_its_segment_renamed_by_a_promotion() {
        let real = dir("formrenamed");
        let held = Vault::create(&real, &cipher(4)).unwrap();
        let d = held.dir();
        let v = held.vault();
        let open = "par-00000023-0000000000185871-6b30-.sup";
        let fenced = "par-00000023-0000000000185871-6b30-6b31.sup";
        let other = "par-00000023-0000000000185872-6b30-6b31.sup";
        put(&d.join(open), &b"a segment ".repeat(100));
        put(&d.join(other), &b"another segment ".repeat(100));
        v.persist(&pair(open, None), false).unwrap();
        v.persist(&pair(other, None), false).unwrap();
        let form = "zpg-00000023-0000000000185871.zpg";
        put(&d.join(form), &b"a form file ".repeat(2000));
        // The promotion's rename, between the form's write and its
        // envelope.
        let made = hard_link(d.join(open), d.join(fenced));
        assert!(matches!(made, Ok(Linked::Made)));
        remove_file(d.join(open)).unwrap();
        {
            let files = v.files();
            assert!(
                !files.contains_key(open) && files.get(fenced).is_some_and(|e| e.disk.is_some()),
                "the premise: the segment under its new name alone, with its envelope"
            );
        }
        let renamed = |v: &Vault| v.counts.forms_renamed.load(Ordering::Relaxed);
        assert!(v.persist_form(open, form, None).unwrap().0);
        assert_eq!(renamed(v), 1);
        let e = v.files().get(form).cloned().unwrap();
        assert!(
            e.disk.is_some() && e.mem.is_none(),
            "the form file has its envelope"
        );
        assert_eq!(v.counts().files, 0, "no memory file left");
        // The envelope is the segment's own form file: a reopen finds it
        // beside the segment under its new name.
        let (env, of) = (e.disk.unwrap(), v.files().get(fenced).cloned().unwrap());
        assert!(env.token == of.disk.unwrap().token && env.kind == Kind::Form);
        // Retired, under no name: nobody's, and no envelope.
        let gone = "zpg-00000024-0000000000190000.zpg";
        put(&d.join(gone), &b"a form file ".repeat(2000));
        assert!(
            !v.persist_form("par-00000024-0000000000190000-6b31-.sup", gone, None)
                .unwrap()
                .0
        );
        assert_eq!(renamed(v), 2);
        assert!(v.files().get(gone).is_some_and(|e| e.disk.is_none()));
        let _ = std::fs::remove_dir_all(&real);
    }

    /// A form file built cold, read back whole by its build through the
    /// cache's view of it, holds nothing of the cache once it has its
    /// envelope: a build no reader waits for takes no room from what they
    /// read. One not built cold stays as its build left it.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_cold_forms_view_holds_nothing_once_it_has_its_envelope() {
        for cold in [true, false] {
            let real = dir("coldview");
            let held = Vault::create(&real, &cipher(4)).unwrap();
            let (d, v) = (held.dir(), held.vault());
            let seg = "par-00000023-0000000000185871-6b30-.sup";
            let form = "zpg-00000023-0000000000185871.zpg";
            put(&d.join(seg), &b"a segment ".repeat(100));
            v.persist(&pair(seg, None), false).unwrap();
            let bytes = b"a form file ".repeat(200_000);
            put(&d.join(form), &bytes);
            let view = v.page_of(form).unwrap();
            let share = || view.resident(0, bytes.len());
            assert_eq!(share(), 1.0, "premise: the build's view, whole");
            let skip = || false;
            let ask: Option<&dyn Fn() -> bool> = cold.then_some(&skip);
            v.pager.hold_evictor(true);
            assert!(v.persist_form(seg, form, ask).unwrap().0);
            assert_eq!(v.pager.asked_back() > 0, cold);
            v.pager.hold_evictor(false);
            if cold {
                crate::bytes::wait_for("the view given back", || view.present_chunks() == 0);
            }
            let hold = v.pager.hold();
            assert!(view.ensure(0, 1), "read again from its envelope");
            drop((hold, view));
            let _ = std::fs::remove_dir_all(&real);
        }
    }

    /// The evictor is the last to hold a file the store lets go of while a
    /// pass waits for its readers, and in a store kept in one file it looks
    /// at the room that leaves where no sync covered it (`One::looked`). It
    /// says to the door what covers it, and goes on giving back: the thread
    /// gone, the cache was held to no budget.
    #[test]
    #[cfg(all(feature = "cipher", target_os = "linux"))]
    fn the_evictor_lets_go_of_a_file_no_sync_covered_and_goes_on() {
        let real = dir("evictorlast");
        let held = Vault::create(&real, &cipher(4)).unwrap();
        held.vault().keep_in(One::create(&real).unwrap());
        let (d, v) = (held.dir(), held.vault());
        let (whole, index) = ("par-1.sup", "par-1.oidx");
        let bytes = b"a file's bytes ".repeat(100_000);
        put(&d.join(whole), &bytes);
        v.persist(&pair(whole, None), false).unwrap();
        // An index composed after its segment had its envelope, as an open
        // that found none composes one: its own rides a sync to come.
        put(&d.join(index), &bytes);
        let one = v.one().unwrap();
        let names = one.names();
        v.persist(&pair(whole, Some(index)), false).unwrap();
        let env = one.names().into_iter().find(|n| !names.contains(n));
        assert!(one.unsynced(&env.unwrap()), "premise: no sync covers it");
        let all_read = |p: &Paged| {
            let _hold = v.pager.hold();
            assert!(p.ensure(0, bytes.len()));
        };
        let view = v.page_of(index).unwrap();
        all_read(&view);
        // A reader the evictor's pass waits out, with the view's units marked.
        let reader = v.pager.hold();
        view.forget(0, bytes.len());
        let holders = || Arc::strong_count(&view);
        crate::bytes::wait_for("the pass holds the view", || holders() > 2);
        remove_file(d.join(index)).unwrap();
        let last = Arc::downgrade(&view);
        drop(view);
        assert!(last.strong_count() > 0, "premise: the pass holds it alone");
        drop(reader);
        crate::bytes::wait_for("the view gone", || last.strong_count() == 0);
        let view = v.page_of(whole).unwrap();
        all_read(&view);
        view.forget(0, bytes.len());
        crate::bytes::wait_for("the next given back", || view.present_chunks() == 0);
        drop((view, held));
        let _ = std::fs::remove_dir_all(&real);
    }

    /// An envelope whose write fails, a segment's, its index's or a form
    /// file's, leaves no file of it and none of the one written ahead of
    /// it, in a store of files and in one kept in one, and the write tried
    /// again makes it: a device that is full stayed so by what the store
    /// had written there and knew nothing of. And so does the envelope of
    /// an index the store let go of while it was written.
    #[test]
    #[cfg(feature = "cipher")]
    fn an_envelope_that_fails_leaves_no_file() {
        fn full(name: &str, kind: &str) -> Result<()> {
            let ends = match kind {
                "" => !name.contains('.'),
                k => name.ends_with(k),
            };
            if ends {
                return Err(Error::from_raw_os_error(libc::ENOSPC));
            }
            Ok(())
        }
        let hooks: [(&str, EnvelopeHook); 5] = [
            ("segment", |_, n| full(n, "")),
            ("index", |_, n| full(n, ".o.tmp")),
            ("form", |_, n| full(n, ".z.tmp")),
            ("gone", |v, n| {
                if n.ends_with(".o.tmp") {
                    v.files().remove("ord-1.oidx").expect("premise: the index");
                }
                Ok(())
            }),
            // The one file with no envelope yet: the form.
            ("form gone", |v, _| {
                v.files().names.retain(|_, e| e.disk.is_some());
                Ok(())
            }),
        ];
        for in_one in [false, true] {
            for (what, hook) in hooks {
                let tag = format!("{what}, in one file {in_one}");
                let real = dir(&format!("envfail-{what}-{in_one}"));
                let held = Vault::create(&real, &cipher(4)).unwrap();
                if in_one {
                    held.vault().keep_in(One::create(&real).unwrap());
                }
                let d = held.dir();
                let v = held.vault();
                let envelopes = || -> Vec<String> {
                    let mut names = match v.one() {
                        Some(one) => one.names(),
                        None => on_disk(&real).into_iter().map(|(n, _)| n).collect(),
                    };
                    names.retain(|n| n.starts_with("x-"));
                    names
                };
                put(&d.join("par-1.sup"), &b"a segment ".repeat(100));
                put(&d.join("ord-1.oidx"), &b"an index ".repeat(100));
                let pairs = pair("par-1.sup", Some("ord-1.oidx"));
                let form = what.starts_with("form");
                let gone = what.ends_with("gone");
                if form {
                    v.persist(&pairs, false).unwrap();
                    put(&d.join("zpg-1.zpg"), &b"a form file ".repeat(100));
                }
                let persist = || match form {
                    true => v
                        .persist_form("par-1.sup", "zpg-1.zpg", None)
                        .map(|(made, _)| assert_eq!(made, !gone, "{tag}")),
                    false => v.persist(&pairs, false).map(drop),
                };
                let before = envelopes();
                *ENVELOPE_HOOK.lock().unwrap() = Some((real.clone(), hook));
                let r = persist();
                *ENVELOPE_HOOK.lock().unwrap() = None;
                if gone {
                    r.unwrap();
                    assert_eq!(
                        envelopes().len(),
                        1 + usize::from(form),
                        "{tag}: {:?}",
                        envelopes()
                    );
                } else {
                    let e = r.expect_err(&tag);
                    assert_eq!(e.raw_os_error(), Some(libc::ENOSPC), "{tag}: {e}");
                    // A segment's own stands where its index's failed
                    // behind it, named by the store and removed with it.
                    let behind = usize::from(what == "index" && !in_one);
                    assert_eq!(
                        envelopes().len(),
                        before.len() + behind,
                        "{tag}: {:?} and {before:?}",
                        envelopes()
                    );
                    persist().unwrap_or_else(|e| panic!("{tag}: again: {e}"));
                    assert_eq!(envelopes().len(), 2 + usize::from(form), "{tag}");
                }
                drop(held);
                let _ = std::fs::remove_dir_all(&real);
            }
        }
    }

    /// A form file written again for the same segment leaves the view over
    /// the one before reading what it read: the second envelope is a file
    /// of its own, renamed over the first's name, and the first's bytes
    /// stay under the mapping a reader holds. Written in place, the first
    /// view would read the second's bytes under the first's header, and
    /// none of them passes its tag. And the name the first is kept under
    /// meanwhile takes the envelope with it only when it is the last.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_form_file_written_again_leaves_the_view_over_the_first_reading_the_first() {
        let real = dir("formagain");
        // A cache with no room: a file is read from its envelope, by the
        // chunk, when something wants it.
        let held = Vault::create(&real, &cipher(4).cache_bytes(4096)).unwrap();
        let d = held.dir();
        let v = held.vault();
        put(&d.join("par-1.sup"), &b"a segment ".repeat(100));
        v.persist(&pair("par-1.sup", None), false).unwrap();
        let first = b"the first coding of the form, ".repeat(2000);
        let second = b"another coding of it, and a longer file, ".repeat(3000);
        put(&d.join("zpg-1.zpg"), &first);
        assert!(v.persist_form("par-1.sup", "zpg-1.zpg", None).unwrap().0);
        let forms = |real: &Path| {
            on_disk(real)
                .into_iter()
                .filter(|(n, _)| n.ends_with(".z"))
                .count()
        };
        assert_eq!(forms(&real), 1);
        // A reader's view of the first, nothing of it read yet.
        let old = map(d.join("zpg-1.zpg")).unwrap();
        rename(d.join("zpg-1.zpg"), d.join("dead-1")).unwrap();
        put(&d.join("zpg-1.zpg"), &second);
        assert!(v.persist_form("par-1.sup", "zpg-1.zpg", None).unwrap().0);
        assert_eq!(forms(&real), 1, "one envelope a segment's form");
        {
            let _held = v.pager().hold();
            let mut got = vec![0u8; first.len()];
            old.read_at(0, &mut got).unwrap();
            assert!(got == first, "the first view read other bytes");
        }
        v.pager().check().unwrap();
        assert!(read(d.join("zpg-1.zpg")).unwrap() == second);
        // The first's name goes, and the envelope under the name they
        // share is the second's and stays.
        drop(old);
        remove_file(d.join("dead-1")).unwrap();
        assert_eq!(
            forms(&real),
            1,
            "the second's envelope went with the first's name"
        );
        assert!(read(d.join("zpg-1.zpg")).unwrap() == second);
        // And with the last name, it goes.
        remove_file(d.join("zpg-1.zpg")).unwrap();
        assert_eq!(forms(&real), 0);
    }

    /// A stated memory's room carries the least of it the cache is given,
    /// which stands whatever is coming; a size or a room of the caller's
    /// own is left as it was.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_stated_room_keeps_its_least() {
        use super::super::pager::Room;
        let stated = || Some((3 << 20, |held: u64| held + 1));
        let coming = Arc::new(Coming::default());
        let mem = Arc::new(Descriptor::new(memfile().unwrap()));
        coming.expect(&mem, 1 << 30);
        let own = cipher(7).within(stated()).room;
        let room = PlatformRoom(own, coming);
        let read = room.read(&Pager::new(0), std::time::Duration::ZERO);
        assert_eq!((read.map(|s| s.room), room.floor()), (Some(0), 3 << 20));
        assert!(cipher(7).cache_bytes(1).within(stated()).room.is_none());
        let given = cipher(7).cache_room(|_| None).within(stated()).room;
        assert_eq!(given.map(|(least, _)| least), Some(0));
    }

    /// An ordered index composed again for a segment that has its envelope,
    /// as an open under `KeyCheck::AtFirstRead` does, leaves the view the
    /// segment keeps of the one before reading what it read: the second
    /// envelope is a file of its own, as a form's is.
    #[test]
    #[cfg(feature = "cipher")]
    fn an_index_composed_again_leaves_the_view_over_the_first_reading_the_first() {
        for in_one in [false, true] {
            let real = dir(&format!("again-{in_one}"));
            let held = Vault::create(&real, &cipher(4).cache_bytes(4096)).unwrap();
            if in_one {
                held.vault().keep_in(One::create(&real).unwrap());
            }
            let (d, v) = (held.dir(), held.vault());
            let (whole, index) = ("par-1.sup", "ord-1.oidx");
            let made = d.join(format!("{index}.tmp"));
            let first = b"the index as it was, ".repeat(2000);
            let second = b"the index composed again, ".repeat(3000);
            put(&d.join(whole), &b"a segment ".repeat(100));
            put(&d.join(index), &first);
            let pairs = pair(whole, Some(index));
            v.persist(&pairs, false).unwrap();
            // A view with nothing of it read yet.
            let old = map(d.join(index)).unwrap();
            put(&made, &second);
            rename(made, d.join(index)).unwrap();
            v.persist(&pairs, true).unwrap();
            {
                let _held = v.pager().hold();
                let mut got = vec![0u8; first.len()];
                old.read_at(0, &mut got).unwrap();
                assert!(got == first, "in one file {in_one}: other bytes");
            }
            v.pager().check().unwrap();
            assert!(read(d.join(index)).unwrap() == second);
            drop(old);
            drop(held);
            let _ = std::fs::remove_dir_all(&real);
        }
    }

    /// The least of a cache that follows the platform's room is a share of a
    /// small limit, of the one its room was last read under.
    #[test]
    #[cfg(feature = "cipher")]
    fn the_least_of_a_following_cache_is_a_share_of_a_small_limit() {
        use super::super::pager::Room;
        const MIB: u64 = 1 << 20;
        for (limit, least) in [(192, 24), (256, 32), (512, 64), (4096, 64)] {
            assert_eq!(room_floor(limit * MIB), least * MIB, "{limit} MiB");
        }
        let room = PlatformRoom(None, Arc::default());
        assert!(room
            .read(&Pager::new(0), std::time::Duration::ZERO)
            .is_some());
        let limit = PLATFORM_LIMIT.load(Ordering::Relaxed);
        assert_ne!(limit, u64::MAX, "a reading that left no limit");
        assert_eq!(room.floor(), room_floor(limit));
    }

    /// No child is forked while the last reading of the room is held: its copy
    /// of the lock would be held for good, and the store it opens reads its
    /// room.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_fork_waits_for_the_last_reading_of_the_room() {
        let held = hold_registered();
        assert!(READINGS.0.try_lock().is_err(), "the child's copy held");
        drop(held);
    }

    /// One reading of the platform serves each cache it counted that comes
    /// while it is young, as of when it was taken: what the cache held then
    /// and its share of the slack, the time its next is due by, and what the
    /// process had claimed. A cache it did not count, and one it is too old
    /// for, has one taken; where the platform says nothing the last stands.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_reading_of_the_room_serves_every_cache_it_counted_while_it_is_young() {
        use std::time::{Duration, Instant};
        const HOUR: Duration = Duration::from_secs(3600);
        let caches = [Pager::new(0), Pager::new(0), Pager::new(0)];
        let born = Instant::now();
        let taken = std::cell::Cell::new(0u64);
        // The nth reading, of the first two caches, taken an hour since.
        let mut read = |_: &Pager| {
            let n = taken.get() + 1;
            taken.set(n);
            let r = Reading {
                at: born - HOUR,
                claimed: 100 * n,
                slack: -20,
                held: vec![
                    (Arc::downgrade(&caches[0]), 1000 * n),
                    (Arc::downgrade(&caches[1]), 5),
                ],
            };
            Some((r, Vec::new()))
        };
        let says = |room, n: u64| {
            let (at, claimed) = (born - HOUR, 100 * n);
            Some(Seen { room, at, claimed })
        };
        let all = Readings::new();
        let mut ask = |i: usize, within| all.share(&caches[i], within, &mut read);
        assert_eq!(ask(0, 9 * HOUR), says(990, 1));
        assert_eq!(ask(0, 9 * HOUR), says(990, 1), "the same, and none taken");
        assert_eq!(
            ask(1, 9 * HOUR),
            says(0, 1),
            "the other's, no less than none"
        );
        assert_eq!(taken.get(), 1);
        assert_eq!(ask(1, HOUR), says(0, 2), "too old for one that asks sooner");
        assert_eq!(ask(0, 9 * HOUR), says(1990, 2), "which serves the first");
        assert_eq!(ask(2, 9 * HOUR), says(0, 3), "one no reading counted");
        assert_eq!(taken.get(), 3);
        let none = &mut |_: &Pager| None;
        assert_eq!(all.share(&caches[0], HOUR, none), None);
        assert_eq!(all.share(&caches[0], 9 * HOUR, none), says(2990, 3));
        caches.iter().for_each(|p| p.stop());
    }

    /// While a reading is taken nobody waits for it: a cache the last one
    /// counted has the last, less than twice as old as it asks, one it did
    /// not count takes its own, and the lock is free to a `fork`. The later
    /// of two is kept; and one begun too long ago is not waited on.
    #[test]
    #[cfg(feature = "cipher")]
    fn nobody_waits_for_a_reading_of_the_room_being_taken() {
        use std::time::{Duration, Instant};
        const HOUR: Duration = Duration::from_secs(3600);
        let caches = [Pager::new(0), Pager::new(0)];
        let born = Instant::now();
        // A reading of the first cache alone, taken `ago`.
        let of = |ago: Duration, held: u64| {
            let r = Reading {
                at: born - ago,
                claimed: 0,
                slack: 0,
                held: vec![(Arc::downgrade(&caches[0]), held)],
            };
            Some((r, Vec::new()))
        };
        let room = |s: Option<Seen>| s.map(|s| s.room);
        let none = &mut |_: &Pager| -> Option<Taken> { panic!("a reading taken") };
        let all = Readings::new();
        let first = all.share(&caches[0], HOUR, &mut |_| of(3 * HOUR, 1));
        assert_eq!(room(first), Some(1));
        let mut inside = |_: &Pager| {
            assert!(all.0.try_lock().is_ok(), "the lock held over a reading");
            assert_eq!(room(all.share(&caches[0], 2 * HOUR, none)), Some(1));
            // Three hours are more than twice one: too old even so. Its own
            // reading, the later, is the one kept.
            let own = all.share(&caches[0], HOUR, &mut |_| of(HOUR, 2));
            assert_eq!(room(own), Some(2));
            of(2 * HOUR, 3)
        };
        let outer = all.share(&caches[0], 2 * HOUR, &mut inside);
        assert_eq!(room(outer), Some(3), "whoever took it has its own");
        assert_eq!(room(all.share(&caches[0], 2 * HOUR, none)), Some(2));
        // None is being taken any more, so one as old as it asks is too old.
        let next = all.share(&caches[0], HOUR, &mut |_| of(HOUR, 4));
        assert_eq!(room(next), Some(4));
        // Begun by one that ended without it.
        lock(&all.0).begun = Some(born - HOUR);
        let next = all.share(&caches[0], HOUR, &mut |_| of(HOUR, 5));
        assert_eq!(room(next), Some(5));
        // And a cache the last did not count takes its own beside another's.
        lock(&all.0).begun = Some(Instant::now());
        let own = all.share(&caches[1], 2 * HOUR, &mut |_| of(HOUR, 6));
        assert_eq!(room(own), Some(0));
        caches.iter().for_each(|p| p.stop());
    }

    /// A room gives way at once to what its store announces: the bytes
    /// said, every one ever, are what the cache's budget is lowered by
    /// between two readings (`Room::claimed`), a test's room carrying its
    /// own store's alone and the platform's the buffers the process has
    /// mapped as well; and a reading is less what is still to come.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_room_carries_what_its_store_announces() {
        use super::super::pager::Room;
        let coming = Arc::new(Coming::default());
        let mem = Arc::new(Descriptor::new(memfile().unwrap()));
        let fixed: StoreRoom = (7 << 20, Arc::new(|_| Some(1 << 30)));
        let room = PlatformRoom(Some(fixed), coming.clone());
        let who = Pager::new(0);
        let read = || {
            let seen = room.read(&who, std::time::Duration::ZERO)?;
            assert_eq!(seen.claimed, room.claimed());
            Some(seen.room)
        };
        assert_eq!(room.floor(), 7 << 20, "the room's own least");
        assert_eq!(room.claimed(), 0);
        assert_eq!(read(), Some(1 << 30));
        coming.expect(&mem, 5 << 20);
        assert_eq!(room.claimed(), 5 << 20);
        assert_eq!(read(), Some((1 << 30) - (5 << 20)));
        // Beside the platform's room: over a room with nothing announced
        // by exactly what was, read where the buffers stood still.
        let (plat, bare) = (
            PlatformRoom(None, coming.clone()),
            PlatformRoom(None, Arc::default()),
        );
        let over = loop {
            let before = bare.claimed();
            let with = plat.claimed();
            if bare.claimed() == before {
                break with - before;
            }
        };
        assert_eq!(over, 5 << 20);
        // Announced with no reading between, as under a cache of a stated
        // size: the list is of the files a writer still holds.
        for _ in 0..100 {
            let mem = Arc::new(Descriptor::new(memfile().unwrap()));
            coming.expect(&mem, 0);
        }
        assert_eq!(lock(&coming.files).len(), 2, "one held, and the last");
        // The file gone, nothing is coming, and what was said was said.
        drop(mem);
        assert_eq!(coming.bytes(), 0);
        assert_eq!(read(), Some(1 << 30));
        assert_eq!(room.claimed(), 5 << 20);
    }

    /// A file a writer announces (`expect`) is out of the room its store's
    /// cache follows from where it is announced: the bytes it is still to
    /// hold, which shrink as it is written and are nothing once it holds
    /// what was said, has its envelope, or is gone. The room here is a
    /// test's, one figure, and the cache holds nothing, so its budget is
    /// the room less what is coming.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_file_announced_is_out_of_the_room_until_it_is_written() {
        const MIB: u64 = 1 << 20;
        let real = dir("coming");
        let room = 64 * MIB;
        let held = Vault::create(&real, &cipher(3).cache_room(move |_| Some(room))).unwrap();
        let (v, d) = (held.vault().clone(), held.dir());
        let budget = |want: u64, what: &str| {
            crate::bytes::wait_for_with(
                || v.pager().budget() == want,
                || {
                    format!(
                        "{what}: a budget of {} for {want}, {} coming",
                        v.pager().budget(),
                        v.coming.bytes()
                    )
                },
            );
        };
        budget(room, "the room alone");
        // Written in two parts, the second past what was said.
        let mut f = create(d.join("compact-1.tmp")).unwrap();
        expect(d.join("compact-1.tmp"), 20 * MIB);
        assert_eq!(v.counts().expected, 20 * MIB);
        budget(room - 20 * MIB, "less the file announced");
        f.write_all(&vec![7u8; 8 << 20]).unwrap();
        budget(room - 12 * MIB, "less what of it is still to come");
        f.write_all(&vec![7u8; 16 << 20]).unwrap();
        budget(room, "a file written past what was said");
        drop(f);
        remove_file(d.join("compact-1.tmp")).unwrap();
        // Removed short of what was said.
        let f = create(d.join("compact-2.tmp")).unwrap();
        expect(d.join("compact-2.tmp"), 10 * MIB);
        budget(room - 10 * MIB, "less a second file");
        drop(f);
        remove_file(d.join("compact-2.tmp")).unwrap();
        budget(room, "a file removed");
        // Given its envelope short of what was said: the cache's own from
        // there, counted in what it holds.
        put(&d.join("par-3-key.sup"), &vec![9u8; 2 << 20]);
        expect(d.join("par-3-key.sup"), 9 * MIB);
        budget(room - 7 * MIB, "less a third");
        persist(&d, || vec![("par-3-key.sup".to_string(), None)]).unwrap();
        budget(room, "a file with its envelope");
        // A name the store does not hold, and a file that passes to the
        // directory under its own name, are announced to nobody.
        expect(d.join("compact-9.tmp"), 5 * MIB);
        expect(d.join("manifest"), 5 * MIB);
        assert_eq!(v.counts().expected, 39 * MIB);
        assert_eq!(v.coming.bytes(), 0);
        drop(held);
        let _ = std::fs::remove_dir_all(&real);
    }

    /// A kept file is written, read, mapped, renamed, linked and removed
    /// through the door as a file on disk is, and none of it reaches the
    /// directory: only a persist does, as an envelope whose name and bytes
    /// say nothing of the file's.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_kept_file_lives_in_memory_and_reaches_the_directory_as_an_envelope() {
        let real = dir("kept");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        let d = held.dir();
        let body = b"the fence key-00750 and a value nobody may read".repeat(300);
        put(&d.join("seal-1.tmp"), &body);
        assert!(exists(d.join("seal-1.tmp")));
        assert_eq!(len(d.join("seal-1.tmp")).unwrap(), body.len() as u64);
        rename(d.join("seal-1.tmp"), d.join("par-1-key-00750.sup")).unwrap();
        assert!(!exists(d.join("seal-1.tmp")));
        assert_eq!(read(d.join("par-1-key-00750.sup")).unwrap(), body);
        let m = map(d.join("par-1-key-00750.sup")).unwrap();
        assert!(m.piecewise(), "a kept file is read by the piece");
        assert_eq!(m.lends(), 0, "a paged mapping lends nothing whole");
        // The touches below read a byte at each page's start; a sum of zero
        // says none was read only while those bytes are not zero.
        let page = crate::bytes::os_page_size();
        assert!(
            body.iter().step_by(page).all(|&b| b != 0),
            "the body has a byte that is not zero at every page's start"
        );
        assert_eq!(
            m.touch(0, body.len()),
            0,
            "and lends nothing that was not asked for"
        );
        {
            let _held = held.vault().pager().hold();
            assert_eq!(m.slice_at(0, body.len()).unwrap(), &body[..]);
            assert_eq!(m.slice_at(77, 5000).unwrap(), &body[77..5077]);
            assert!(m.slice_at(1, body.len()).is_none(), "past the end");
            assert_eq!(
                m.touch(0, body.len()),
                0,
                "a paged mapping is not touched, its pages present or not"
            );
        }
        let mut again = Vec::new();
        open(d.join("par-1-key-00750.sup"))
            .unwrap()
            .read_to_end(&mut again)
            .unwrap();
        assert_eq!(again, body);
        assert_eq!(
            on_disk(&real)
                .iter()
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>(),
            vec![MARKER],
            "nothing of a kept file is in the directory before a persist"
        );
        put(&d.join("ord-1.oidx"), b"an index over key-00750");
        let files = held
            .vault()
            .persist(&pair("par-1-key-00750.sup", Some("ord-1.oidx")), true)
            .unwrap();
        let (token, _) = files[0];
        let names: Vec<String> = on_disk(&real).into_iter().map(|(n, _)| n).collect();
        assert_eq!(
            names,
            vec![
                MARKER.to_string(),
                disk_name(&token, Kind::Seg),
                disk_name(&token, Kind::Ord)
            ]
        );
        for (name, bytes) in on_disk(&real) {
            assert!(!name.contains("00750"), "{name} carries the fence");
            assert!(!holds(&bytes, b"key-00750"), "{name} holds a key");
            assert!(!holds(&bytes, b"nobody may read"), "{name} holds a value");
        }
        // A name the store does not hold: an error for a manifest, which
        // would name nothing, and passed over for a seal's own call, whose
        // piece a promotion may have renamed under it. And the door's call
        // is nothing at all for a directory that is not a store's.
        assert!(held
            .vault()
            .persist(&pair("pcs-9.sup", None), true)
            .is_err());
        assert!(held
            .vault()
            .persist(&pair("pcs-9.sup", None), false)
            .unwrap()
            .is_empty());
        persist(&d, || pair("pcs-9.sup", None)).unwrap();
        persist(&real, || pair("pcs-9.sup", None)).unwrap();
        // A second persist writes nothing: the envelope is the file.
        let before = on_disk(&real);
        assert_eq!(
            held.vault()
                .persist(&pair("par-1-key-00750.sup", Some("ord-1.oidx")), true)
                .unwrap()[0]
                .0,
            token
        );
        assert_eq!(on_disk(&real), before);
        // A link shares the envelope, and the envelope goes with the last
        // name over it.
        let made = hard_link(d.join("par-1-key-00750.sup"), d.join("par-1-wide.sup"));
        assert!(matches!(made, Ok(Linked::Made)));
        assert!(hard_link(d.join("par-1-key-00750.sup"), d.join("par-1-wide.sup")).is_err());
        remove_file(d.join("par-1-key-00750.sup")).unwrap();
        assert!(real.join(disk_name(&token, Kind::Seg)).exists());
        assert_eq!(read(d.join("par-1-wide.sup")).unwrap(), body);
        remove_file(d.join("par-1-wide.sup")).unwrap();
        assert!(!real.join(disk_name(&token, Kind::Seg)).exists());
        assert!(remove_file(d.join("par-1-wide.sup")).is_err());
        remove_file(d.join("ord-1.oidx")).unwrap();
        assert!(!real.join(disk_name(&token, Kind::Ord)).exists());
    }

    /// A file operation that did not come through the door finds no
    /// directory to act in, and writes nothing.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_path_the_door_is_not_in_front_of_writes_nothing() {
        let real = dir("decoy");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        let d = held.dir();
        assert!(OsFile::create(d.join("seg-1.sup")).is_err());
        assert!(std::fs::write(d.join("seg-1.sup"), b"plaintext").is_err());
        assert!(std::fs::read_dir(&d).is_err());
        assert_eq!(on_disk(&real).len(), 1, "the marker alone");
        // A name nobody classed is kept, not passed to the directory.
        put(&d.join("something-new"), b"plaintext nobody planned for");
        assert_eq!(on_disk(&real).len(), 1);
        drop(held);
        // And with the store closed the door is the standard library's
        // again, which finds the same nothing.
        assert!(create(d.join("seg-1.sup")).is_err());
    }

    /// The log and the manifest are the directory's own files, under their
    /// own names: the engine seals what it writes into them.
    #[test]
    #[cfg(feature = "cipher")]
    fn the_log_and_the_manifest_pass_to_the_directory() {
        let real = dir("pass");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        let d = held.dir();
        put(&d.join("wal-00000000"), b"sealed by the engine");
        put(&d.join("manifest.tmp"), b"sealed too");
        rename(d.join("manifest.tmp"), d.join("manifest")).unwrap();
        assert_eq!(
            std::fs::read(real.join("wal-00000000")).unwrap(),
            b"sealed by the engine"
        );
        assert_eq!(std::fs::read(real.join("manifest")).unwrap(), b"sealed too");
        assert_eq!(len(d.join("manifest")).unwrap(), 10);
        assert_eq!(super::real(d.join("manifest")), real.join("manifest"));
        assert_eq!(super::real(d.join("seg-1.sup")), d.join("seg-1.sup"));
        assert_eq!(super::real(real.join("manifest")), real.join("manifest"));
        let mut listed = names(&d).unwrap();
        listed.sort();
        assert_eq!(listed, vec!["manifest", "wal-00000000"]);
        assert!(rename(d.join("manifest"), d.join("seg-1.sup")).is_err());
        sync_dir(&d).unwrap();
        remove_file(d.join("wal-00000000")).unwrap();
        assert!(!exists(d.join("wal-00000000")));
    }

    /// A store reopened finds a file a manifest named by its token and its
    /// wrapped key, reads it back as it was written, and sweeps an envelope
    /// no manifest named; a file with an envelope is not written again.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_reopened_store_reads_what_was_named_and_sweeps_what_was_not() {
        let real = dir("reopen");
        let body: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        let (token, wrapped, orphan) = {
            let held = Vault::create(&real, &cipher(1)).unwrap();
            let d = held.dir();
            put(&d.join("seg-1.sup"), &body);
            put(&d.join("ord-1.oidx"), b"index");
            put(&d.join("seg-2.sup"), b"sealed and never named");
            let v = held.vault();
            let (token, wrapped) = v
                .persist(&pair("seg-1.sup", Some("ord-1.oidx")), true)
                .unwrap()[0];
            let (orphan, _) = v.persist(&pair("seg-2.sup", None), true).unwrap()[0];
            assert_eq!(v.counts.persisted.load(Ordering::Relaxed), 3);
            (token, wrapped, orphan)
        };
        let held = Vault::open(&real, &cipher(1)).unwrap();
        let d = held.dir();
        let v = held.vault();
        assert!(
            names(&d).unwrap().is_empty(),
            "nothing is known before a manifest"
        );
        v.adopt("seg-1.sup", token, wrapped, Some("ord-1.oidx"));
        v.adopt("par-1.sup", token, wrapped, None);
        assert_eq!(v.sweep().unwrap(), 1);
        assert!(!real.join(disk_name(&orphan, Kind::Seg)).exists());
        assert_eq!(len(d.join("seg-1.sup")).unwrap(), body.len() as u64);
        let m = map(d.join("seg-1.sup")).unwrap();
        assert_eq!(
            v.pager().counts().fills,
            0,
            "a length and a map decrypt nothing"
        );
        {
            let _held = v.pager().hold();
            assert_eq!(m.slice_at(100_000, 10).unwrap(), &body[100_000..100_010]);
        }
        assert_eq!(v.pager().counts().fills, 1, "a read decrypts its chunk");
        assert_eq!(read(d.join("seg-1.sup")).unwrap(), body);
        let chunks = body.len().div_ceil(pager::CHUNK) as u64;
        assert_eq!(v.pager().counts().fills, chunks);
        assert_eq!(read(d.join("par-1.sup")).unwrap(), body);
        assert_eq!(
            v.pager().counts().fills,
            chunks,
            "two names, one copy: nothing is decrypted twice"
        );
        assert!(
            open(d.join("seg-1.sup")).is_err(),
            "a file with its envelope has no descriptor to hand out"
        );
        assert_eq!(read(d.join("ord-1.oidx")).unwrap(), b"index");
        assert!(open_write(d.join("seg-1.sup")).is_err(), "written once");
        // The name another slot had it under goes, and the envelope stays
        // for the name that is left.
        remove_file(d.join("par-1.sup")).unwrap();
        assert!(real.join(disk_name(&token, Kind::Seg)).exists());
    }

    /// A merge's input is counted at its length whether the cache has a view
    /// of the file yet or has none, as after an open: what does not fit a
    /// room's cache is read beside it.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_merges_input_with_no_view_yet_is_counted_at_its_length() {
        let (real, body) = (dir("noview"), vec![7u8; 3 << 20]);
        let of_two = || cipher(1).cache_room(|_| Some(2 << 20));
        let id = {
            let held = Vault::create(&real, &of_two()).unwrap();
            put(&held.dir().join("seg-1.sup"), &body);
            held.vault()
                .persist(&pair("seg-1.sup", None), true)
                .unwrap()[0]
        };
        let held = Vault::open(&real, &of_two()).unwrap();
        let v = held.vault();
        v.adopt("seg-1.sup", id.0, id.1, None);
        let viewed = v.files().get("seg-1.sup").unwrap().page.is_some();
        assert!(!viewed, "premise: no view");
        let hold = v.pager().hold();
        assert!(v.stream_of("seg-1.sup", &hold).unwrap().is_some());
        drop(hold);
        drop(held);
        let _ = std::fs::remove_dir_all(&real);
    }

    /// A byte changed anywhere in an envelope, or a wrapped key that is
    /// another file's, refuses the file.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_changed_envelope_is_refused() {
        let real = dir("damage");
        let body = vec![7u8; 9000];
        let (token, wrapped, other) = {
            let held = Vault::create(&real, &cipher(1)).unwrap();
            let d = held.dir();
            put(&d.join("seg-1.sup"), &body);
            put(&d.join("seg-2.sup"), &body);
            let v = held.vault();
            let a = v.persist(&pair("seg-1.sup", None), true).unwrap()[0];
            let b = v.persist(&pair("seg-2.sup", None), true).unwrap()[0];
            (a.0, a.1, b.1)
        };
        let path = real.join(disk_name(&token, Kind::Seg));
        let good = std::fs::read(&path).unwrap();
        for at in (0..good.len()).step_by(97) {
            let mut bad = good.clone();
            bad[at] ^= 1;
            std::fs::write(&path, &bad).unwrap();
            let held = Vault::open(&real, &cipher(1)).unwrap();
            held.vault().adopt("seg-1.sup", token, wrapped, None);
            // A header that is not one is refused where the file is
            // mapped, and a chunk that fails its tag where it is read;
            // either way the file's bytes are not answered.
            assert!(read(held.dir().join("seg-1.sup")).is_err(), "byte {at}");
        }
        // The version word's too, wherever a header is read: damage in a
        // store's own file, and no later release's.
        let mut bad = good.clone();
        bad[8] ^= 1;
        std::fs::write(&path, &bad).unwrap();
        let held = Vault::open(&real, &cipher(1)).unwrap();
        held.vault().adopt("seg-1.sup", token, wrapped, None);
        let seg = held.dir().join("seg-1.sup");
        for (what, r) in [
            ("length", len(&seg).map(drop)),
            ("map", map(&seg).map(drop)),
        ] {
            let e = r.expect_err(what);
            assert_eq!(e.kind(), ErrorKind::InvalidData, "{what}: {e}");
        }
        drop(held);
        std::fs::write(&path, &good).unwrap();
        let held = Vault::open(&real, &cipher(1)).unwrap();
        held.vault().adopt("seg-1.sup", token, other, None);
        assert!(
            map(held.dir().join("seg-1.sup")).is_err(),
            "another file's key"
        );
        held.vault().adopt("seg-9.sup", token, wrapped, None);
        assert_eq!(read(held.dir().join("seg-9.sup")).unwrap(), body);
        // An ordered index the directory does not hold is not a file of
        // the store: its segment's open finds none and composes it.
        held.vault()
            .adopt("seg-8.sup", token, wrapped, Some("ord-8.oidx"));
        assert!(exists(held.dir().join("seg-8.sup")));
        assert!(!exists(held.dir().join("ord-8.oidx")));
    }

    /// The marker is where a store is refused: a wrong key, a changed
    /// byte, a store that has none, a directory that holds something, a
    /// store open already; and it gives the key's name without the key.
    #[test]
    #[cfg(feature = "cipher")]
    fn the_marker_refuses_what_is_not_the_store() {
        let real = dir("marker");
        assert_eq!(key_id(&real).unwrap(), None);
        assert!(
            Vault::open(&real, &cipher(1)).is_err(),
            "no store under a cipher here"
        );
        refuse_marked(&real).unwrap();
        {
            let held = Vault::create(&real, &cipher(1)).unwrap();
            assert!(Vault::open(&real, &cipher(1)).is_err(), "open already");
            drop(held);
        }
        assert_eq!(key_id(&real).unwrap(), Some(1));
        assert!(refuse_marked(&real).is_err());
        assert!(Vault::create(&real, &cipher(1)).is_err(), "not empty");
        assert!(Vault::open(&real, &cipher(2)).is_err(), "a wrong key");
        drop(Vault::open(&real, &cipher(1)).unwrap());
        let good = std::fs::read(real.join(MARKER)).unwrap();
        assert_eq!(good.len(), MARKER_HEAD + 4 + WRAPPED_V2);
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 1;
            std::fs::write(real.join(MARKER), &bad).unwrap();
            assert!(Vault::open(&real, &cipher(1)).is_err(), "byte {at}");
        }
        std::fs::write(real.join(MARKER), &good[..good.len() - 1]).unwrap();
        assert!(Vault::open(&real, &cipher(1)).is_err(), "cut short");
        assert!(key_id(&real).is_err());
        // The marker's form is checked by what reads it without the key
        // too, where no tag stands behind the check: its name, its version,
        // the word that is zero, its length.
        assert_eq!(marker_key_id(&good).unwrap(), 1);
        for at in [0, 7, 8, 11, 12, 15] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert!(marker_key_id(&bad).is_err(), "byte {at}");
        }
        let mut long = good.clone();
        long.push(0);
        assert!(marker_key_id(&long).is_err());
        let mut other = good.clone();
        other[16] ^= 1;
        assert_eq!(
            marker_key_id(&other).unwrap(),
            0,
            "the key's name is in the clear"
        );
        // A store of a layout before v0.1.0's is refused by its version, by
        // name, and so is one of a layout to come.
        for version in [1u32, 4] {
            let mut old = good.clone();
            old[8..12].copy_from_slice(&version.to_le_bytes());
            let e = marker_key_id(&old).unwrap_err().to_string();
            assert!(e.contains(&format!("of version {version}")), "{e}");
            std::fs::write(real.join(MARKER), &old).unwrap();
            let e = Vault::open(&real, &cipher(1)).err().unwrap().to_string();
            assert!(e.contains(&format!("of version {version}")), "{e}");
        }
        let mut reserved = good.clone();
        reserved[13] = 1;
        let e = marker_key_id(&reserved).unwrap_err().to_string();
        assert!(e.contains("reserved word"), "{e}");
        std::fs::write(real.join(MARKER), &good).unwrap();
    }

    /// The caller's key rotated: the store opens under the new one and no
    /// longer under the old, with the new key's name, and what it wrote
    /// under the old reads back, since no file's key moved.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_rewrapped_store_opens_under_the_new_key_alone() {
        let real = dir("rewrap");
        let (token, wrapped) = {
            let held = Vault::create(&real, &cipher(1)).unwrap();
            put(
                &held.dir().join("seg-1.sup"),
                b"written under the first key",
            );
            held.vault()
                .persist(&pair("seg-1.sup", None), true)
                .unwrap()[0]
        };
        assert!(
            rewrap(&real, &cipher(2), &cipher(3)).is_err(),
            "not the store's key"
        );
        assert_eq!(key_id(&real).unwrap(), Some(1));
        rewrap(&real, &cipher(1), &cipher(2)).unwrap();
        assert_eq!(key_id(&real).unwrap(), Some(2));
        assert!(
            Vault::open(&real, &cipher(1)).is_err(),
            "the old key opens nothing"
        );
        assert!(rewrap(&real, &cipher(1), &cipher(2)).is_err());
        let held = Vault::open(&real, &cipher(2)).unwrap();
        held.vault().adopt("seg-1.sup", token, wrapped, None);
        assert_eq!(
            read(held.dir().join("seg-1.sup")).unwrap(),
            b"written under the first key"
        );
        assert_eq!(
            on_disk(&real)
                .iter()
                .filter(|(n, _)| n.contains("tmp"))
                .count(),
            0
        );
    }

    /// A length asked of a file nothing has read yet is its envelope's
    /// header's, read before any tag, and held to the envelope's own length
    /// first: a header changed to say more is refused, and so is the read
    /// after it, at its tag.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_length_read_before_any_tag_is_held_to_the_envelope() {
        let real = dir("len");
        let name = "seg-1.sup";
        let (token, wrapped) = {
            let held = Vault::create(&real, &cipher(1)).unwrap();
            put(&held.dir().join(name), &[7u8; 10_000]);
            held.vault().persist(&pair(name, None), true).unwrap()[0]
        };
        // A view of the store with the file adopted and nothing read, and
        // the file's path in it.
        let opened = || {
            let held = Vault::open(&real, &cipher(1)).unwrap();
            held.vault().adopt(name, token, wrapped, None);
            let path = held.dir().join(name);
            (held, path)
        };
        assert_eq!(len(&opened().1).unwrap(), 10_000);
        // The one envelope in the directory beside the marker.
        let env = on_disk(&real)
            .into_iter()
            .find(|(n, _)| n.starts_with("x-"))
            .map(|(n, _)| real.join(n))
            .expect("the envelope");
        let good = std::fs::read(&env).unwrap();
        for more in [10_001u64, 1 << 40] {
            let mut bad = good.clone();
            bad[16..24].copy_from_slice(&more.to_le_bytes());
            std::fs::write(&env, &bad).unwrap();
            let (_held, path) = opened();
            let e = len(&path).unwrap_err().to_string();
            assert!(e.contains("another length than it has"), "{more}: {e}");
            assert!(read(&path).is_err(), "{more}");
        }
        // A header of another shape, its length agreeing with it.
        let other = crypt::Header::new(10_000, 9, good[24..40].try_into().unwrap(), 0).unwrap();
        let mut bad = good.clone();
        bad[..crypt::Header::LEN].copy_from_slice(&other.encode());
        bad.resize(other.stored_len() as usize, 0);
        std::fs::write(&env, &bad).unwrap();
        {
            let (_held, path) = opened();
            let e = len(&path).unwrap_err().to_string();
            assert!(e.contains("another shape"), "{e}");
        }
        // And one of the envelope's version before this, which nothing
        // reads: refused by the version, at the header.
        let mut bad = good.clone();
        bad[8..12].copy_from_slice(&1u32.to_le_bytes());
        std::fs::write(&env, &bad).unwrap();
        {
            let (_held, path) = opened();
            let e = len(&path).unwrap_err().to_string();
            assert!(
                e.contains("of version 1; this reader reads version 2"),
                "{e}"
            );
            assert!(read(&path).is_err());
        }
        // A header that says a file of gibibytes over a sparse one that
        // agrees: the cache's view of it is refused at the first chunk's
        // tag, before anything is sized by the header's length. The
        // envelope is mapped whole first (`pager::Back::open`), at the
        // file's length, which the header cannot make larger than the file
        // is, and which is all the map costs a native process. Under
        // qemu-user (8.2) a guest's shared map of a file is laid down first
        // as a shared anonymous map, which the kernel charges: where that
        // is more than its memory and swap (`overcommit_memory` 0, a cloud
        // container with no swap), the map fails with ENOMEM, as it does
        // natively where the address space is under the file's length
        // (`prlimit --as`). A gibibyte is mapped everywhere and held to the
        // tag; sixteen are held to a refusal at the tag or at the map, the
        // test saying which.
        for (huge_len, may_not_map) in [(1u64 << 30, false), (1 << 34, true)] {
            let huge =
                crypt::Header::new(huge_len, 12, good[24..40].try_into().unwrap(), 0).unwrap();
            let mut bad = good.clone();
            bad[..crypt::Header::LEN].copy_from_slice(&huge.encode());
            std::fs::write(&env, &bad).unwrap();
            OsFile::options()
                .write(true)
                .open(&env)
                .unwrap()
                .set_len(huge.stored_len())
                .unwrap();
            let (_held, path) = opened();
            assert_eq!(
                len(&path).unwrap(),
                huge_len,
                "the length agrees with the file"
            );
            let e = map(&path).err().expect("a view of a forged length");
            if may_not_map && e.kind() == ErrorKind::OutOfMemory {
                eprintln!("{huge_len}: refused at the map, which this host cannot make: {e}");
                continue;
            }
            assert!(
                e.to_string().contains("failed its check"),
                "{huge_len}: {e}"
            );
        }
        std::fs::write(&env, &good).unwrap();
        let (_held, path) = opened();
        assert_eq!(read(&path).unwrap(), [7u8; 10_000]);
    }

    /// A manifest sealed opens to what was sealed, and a byte changed, a
    /// sequence changed, a slot cut or another store's slot does not.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_sealed_manifest_opens_whole_or_not_at_all() {
        let real = dir("slot");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        let v = held.vault();
        let files = vec![
            ([3u8; 16], Wrapped::read(&[4u8; WRAPPED]).unwrap()),
            ([5u8; 16], Wrapped::read(&[6u8; WRAPPED_V2]).unwrap()),
        ];
        let slot = v
            .seal_manifest(9, b"the manifest's own bytes", &files, 3, 0)
            .unwrap();
        assert!(!holds(&slot, b"manifest's own"));
        let (m, f, _) = v.open_manifest(&slot).unwrap();
        assert_eq!(
            (m.as_slice(), &f),
            (&b"the manifest's own bytes"[..], &files)
        );
        // Behind a longer slot's tail, as a slot written in place leaves it.
        let mut long = slot.clone();
        long.extend_from_slice(&[0xAB; 40]);
        assert!(v.open_manifest(&long).is_ok());
        for at in 0..slot.len() {
            let mut bad = slot.clone();
            bad[at] ^= 1;
            assert!(v.open_manifest(&bad).is_err(), "byte {at}");
        }
        assert!(v.open_manifest(&slot[..slot.len() - 1]).is_err());
        assert!(v.open_manifest(&[]).is_err());
        let empty = v.seal_manifest(0, b"", &[], 0, 0).unwrap();
        assert_eq!(
            v.open_manifest(&empty).unwrap(),
            (Vec::new(), Vec::new(), None)
        );
        // A slot sealed under the store's own key whose files are not whole
        // files: what no tag refuses, and the parser does.
        let mut body = 3u32.to_le_bytes().to_vec();
        body.extend_from_slice(b"abc");
        body.extend_from_slice(&[0u8; 25]);
        body.extend_from_slice(&[9u8; 16]);
        body.push(WRAPPED as u8);
        body.extend_from_slice(&[9u8; WRAPPED - 5]);
        let sealed = v.seal_store(&slot_aad(4), &body).unwrap();
        let mut ragged = SLOT_MAGIC.to_vec();
        ragged.extend_from_slice(&4u64.to_le_bytes());
        ragged.extend_from_slice(&(sealed.len() as u32).to_le_bytes());
        ragged.extend_from_slice(&sealed);
        assert!(v.open_manifest(&ragged).is_err(), "a ragged tail");
        // And a slot's files held to its manifest's names, one for one.
        let segs = pair("seg-1.sup", None);
        assert!(v.adopt_all(&segs, Vec::new()).is_err());
        assert!(v.adopt_all(&segs, files.clone()).is_err());
        assert!(
            names(held.dir()).unwrap().is_empty(),
            "a refused slot adopts nothing"
        );
        v.adopt_all(&segs, files[..1].to_vec()).unwrap();
        assert_eq!(names(held.dir()).unwrap(), vec!["seg-1.sup"]);
        // Two seals of the same bytes are not the same bytes.
        assert_ne!(
            v.seal_manifest(9, b"the manifest's own bytes", &files, 3, 0)
                .unwrap(),
            slot
        );
        let other_real = dir("slot-other");
        let other = Vault::create(&other_real, &cipher(1)).unwrap();
        assert!(
            other.vault().open_manifest(&slot).is_err(),
            "another store's key"
        );
    }

    /// A log's records open in order to what was sealed, and stop at the
    /// first that was changed, moved, cut, or is another file's.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_log_opens_to_its_records_and_ends_at_the_first_that_fails() {
        let real = dir("log");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        let v = held.vault();
        let (mut log, wrapped) = v.log_begin(4, 5, 4, [7; TAG]).unwrap();
        let batches: [&[u8]; 3] = [b"first batch", b"the second, longer batch", b"3"];
        let mut file = vec![0u8; 68];
        let mut rec = Vec::new();
        let mut ends = Vec::new();
        for b in batches {
            log.seal_into(file.len() as u64, b, &mut rec).unwrap();
            file.extend_from_slice(&rec);
            ends.push(file.len() as u64);
        }
        assert!(!holds(&file, b"second"));
        // And one longer than a page, for the buffers that grow.
        let long = vec![3u8; 3 * crate::bytes::os_page_size()];
        log.seal_into(file.len() as u64, &long, &mut rec).unwrap();
        let grown = [&file[..], &rec[..]].concat();
        let log = v
            .log_resume(4, 5, 4, Some([7; TAG]), wrapped.bytes())
            .unwrap()
            .unwrap();
        assert_eq!(
            v.log_resume(4, 4, 4, Some([7; TAG]), log.chained())
                .unwrap()
                .map(|l| l.id()),
            Some(4),
            "the key wrapped as of the chained kind"
        );
        let mut plain = PlainBuf::with(b"HEAD", 0).unwrap();
        let got = log
            .open_records(&LogStream::whole(&file), 68, [7; TAG], &mut plain)
            .unwrap()
            .ends;
        assert_eq!(&*plain, b"HEADfirst batchthe second, longer batch3");
        assert_eq!(got, vec![(15, ends[0]), (39, ends[1]), (40, ends[2])]);
        // A buffer refused as it is first mapped, and as it grows past a
        // page: an error, and not the log's end.
        for nth in [1, 2] {
            let mut plain = PlainBuf::with(&[], 0).unwrap();
            pager::REFUSE_PLAIN.set(nth);
            let got = log.open_records(&LogStream::whole(&grown), 68, [7; TAG], &mut plain);
            assert_eq!(pager::REFUSE_PLAIN.replace(0), 0, "the premise: a mapping");
            let e = got.err().expect("the end of the log");
            assert_eq!(e.kind(), ErrorKind::OutOfMemory, "{e}");
        }
        // Any byte of the second record changed: the first alone.
        for at in ends[0] as usize..ends[1] as usize {
            let mut bad = file.clone();
            bad[at] ^= 1;
            let mut plain = PlainBuf::with(&[], 0).unwrap();
            let got = log
                .open_records(&LogStream::whole(&bad), 68, [7; TAG], &mut plain)
                .unwrap()
                .ends;
            assert_eq!((&*plain, got.len()), (&b"first batch"[..], 1), "byte {at}");
        }
        // Cut anywhere: the records whole before the cut.
        for cut in 68..file.len() {
            let mut plain = PlainBuf::with(&[], 0).unwrap();
            let got = log
                .open_records(&LogStream::whole(&file[..cut]), 68, [7; TAG], &mut plain)
                .unwrap()
                .ends;
            assert_eq!(
                got.len(),
                ends.iter().filter(|&&e| e as usize <= cut).count()
            );
        }
        // The second record in the first's place is not the first.
        let mut moved = file[..68].to_vec();
        moved.extend_from_slice(&file[ends[0] as usize..ends[1] as usize]);
        assert!(log
            .open_records(
                &LogStream::whole(&moved),
                68,
                [7; TAG],
                &mut PlainBuf::with(&[], 0).unwrap()
            )
            .unwrap()
            .ends
            .is_empty());
        // Another file's cipher, and another file's wrapped key.
        assert!(v
            .log_resume(5, 5, 4, Some([7; TAG]), wrapped.bytes())
            .unwrap()
            .is_none());
        assert!(
            v.log_resume(4, 4, 4, Some([7; TAG]), wrapped.bytes())
                .unwrap()
                .is_none(),
            "another kind"
        );
        let (other, _) = v.log_begin(4, 5, 4, [7; TAG]).unwrap();
        assert!(other
            .open_records(
                &LogStream::whole(&file),
                68,
                [7; TAG],
                &mut PlainBuf::with(&[], 0).unwrap()
            )
            .unwrap()
            .ends
            .is_empty());
        // Zeroes, as a file's unwritten tail reads, are not a record.
        let mut zeros = file.clone();
        zeros.extend_from_slice(&[0u8; 64]);
        assert_eq!(
            log.open_records(
                &LogStream::whole(&zeros),
                68,
                [7; TAG],
                &mut PlainBuf::with(&[], 0).unwrap()
            )
            .unwrap()
            .ends
            .len(),
            3
        );
    }

    /// The look past a failed record of a sealed log finds what it found
    /// before the file was appended to: a later life of the file appends
    /// from where its open's walk ended, its nonces' counts starting again
    /// under a prefix of its own, and a record of its whose count is the
    /// one the failed record's nonce names stands behind the record the
    /// earlier walk took. Scanned in the file's order the look takes the
    /// earlier walk's record whatever is appended, for a second life and a
    /// third; scanned whole under each look in turn, as a writer from
    /// before the one scan did (`OLD_LOOK`), it takes the later life's
    /// (seed 1000790 of the fuzz's `cipher-rollback`).
    #[test]
    #[cfg(feature = "cipher")]
    fn a_look_past_a_hole_finds_what_it_found_before_later_lives_appended() {
        const HEAD: usize = 68;
        let real = dir("log-lives");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        let v = held.vault();
        let (mut first, wrapped) = v.log_begin_v2(4, 5).unwrap();
        let plain_of = |life: usize, i: usize| -> Vec<u8> {
            (0..20 + i)
                .map(|j| (life * 97 + i * 31 + j) as u8)
                .collect()
        };
        let mut file = vec![0x11u8; HEAD];
        let mut rec = Vec::new();
        let mut starts = Vec::new();
        for i in 0..6 {
            starts.push(file.len());
            first
                .seal_into(file.len() as u64, &plain_of(1, i), &mut rec)
                .unwrap();
            file.extend_from_slice(&rec);
        }
        // The hole, record 2: a length past the file's end, so that the
        // look searches by nonce, and a nonce no open drew, whose count of
        // zero names a next of one -- which record 1, ahead of the hole,
        // has, and the first record of every later life.
        let h = starts[2];
        file[h..h + 4].copy_from_slice(&0x7fff_ffffu32.to_le_bytes());
        file[h + 4..h + 12].copy_from_slice(&[0xa5; 8]);
        file[h + 12..h + 16].copy_from_slice(&0u32.to_le_bytes());
        let reader = || {
            v.log_resume(4, 5, 4, None, wrapped.bytes())
                .unwrap()
                .unwrap()
        };
        let log = reader();
        // A walk of the file, every record its looks find taken: what it
        // opens to, and where the looks found what they took.
        let walk = |f: &[u8], old: bool| {
            OLD_LOOK.with(|c| c.set(old));
            LOOK_TOOK.with(|t| t.borrow_mut().clear());
            let src = LogStream::whole(f);
            let mut plain = PlainBuf::with(&[], 0).unwrap();
            let mut o = log.open_records(&src, HEAD, NO_LINK, &mut plain).unwrap();
            while log
                .open_past(&src, &mut o, &mut |_| Ok(()), &mut plain, |_| Some(true))
                .unwrap()
            {}
            OLD_LOOK.with(|c| c.set(false));
            (plain.to_vec(), LOOK_TOOK.with(|t| t.borrow().clone()))
        };
        let want = |lives: &[&[usize]]| -> Vec<u8> {
            let mut w = Vec::new();
            for (life, recs) in lives.iter().enumerate() {
                for &i in *recs {
                    w.extend_from_slice(&plain_of(life + 1, i));
                }
            }
            w
        };
        let before = walk(&file, false);
        assert_eq!(
            before,
            (want(&[&[0, 1, 3, 4, 5]]), vec![starts[3]]),
            "the premise: the look past the hole takes the record behind it"
        );
        assert_eq!(
            walk(&file, true),
            before,
            "the premise: so did the old look"
        );
        // Two lives more, each appended from where the walk ended.
        let mut lives: Vec<&[usize]> = vec![&[0, 1, 3, 4, 5]];
        let appended: [usize; 4] = [0, 1, 2, 3];
        for life in 2..4 {
            let mut next = reader();
            for i in appended {
                next.seal_into(file.len() as u64, &plain_of(life, i), &mut rec)
                    .unwrap();
                file.extend_from_slice(&rec);
            }
            lives.push(&appended);
            assert_eq!(
                walk(&file, false),
                (want(&lives), vec![starts[3]]),
                "life {life}: the look takes what it took before, the lives appended after it"
            );
            let (_, took) = walk(&file, true);
            assert_ne!(
                took,
                vec![starts[3]],
                "life {life}: the premise: the old look takes a later life's record"
            );
        }
    }

    /// A log laid in pages and read where it lies (`LogStream::laid`) is
    /// its stream copied out: the same length and the same bytes at every
    /// offset, whole and cut at every length; and it opens to what the
    /// stream opens to, the same plaintext and the same ends, whole, cut
    /// at every length, and with a bit of any byte of its records changed,
    /// the records past the change looked for by both (`open_past`). And a
    /// record whose length was changed is found past by its nonce, which
    /// the search of a paged file makes over a copy of its stream.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_log_laid_in_pages_opens_as_its_stream_does() {
        const HEAD: usize = 68;
        const PAGE: usize = 128;
        const SKIP: usize = 16;
        let real = dir("log-laid");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        let v = held.vault();
        let (mut log, wrapped) = v.log_begin_v2(4, 5).unwrap();
        // Records of no byte, of a few, of a page's room exactly and of
        // several pages.
        let sizes = [11usize, 24, 0, 1, 300, PAGE - SKIP, 97, 5, 513, 40];
        let mut stream = vec![0x11u8; HEAD];
        let mut rec = Vec::new();
        let mut ends = Vec::new();
        let mut want = Vec::new();
        for (i, &n) in sizes.iter().enumerate() {
            let plain: Vec<u8> = (0..n).map(|j| (i * 31 + j) as u8).collect();
            log.seal_into(stream.len() as u64, &plain, &mut rec)
                .unwrap();
            stream.extend_from_slice(&rec);
            want.extend_from_slice(&plain);
            ends.push((want.len(), stream.len() as u64));
        }
        let log = v
            .log_resume(4, 5, 4, None, wrapped.bytes())
            .unwrap()
            .unwrap();
        // The stream laid: its head, then a header of filler ahead of every
        // page's bytes; and a file's stream copied back out.
        let lay = |stream: &[u8]| -> Vec<u8> {
            let mut file = stream[..HEAD].to_vec();
            file.extend_from_slice(&[0xEE; SKIP]);
            for &b in &stream[HEAD..] {
                if file.len().is_multiple_of(PAGE) {
                    file.extend_from_slice(&[0xEE; SKIP]);
                }
                file.push(b);
            }
            file
        };
        let unlay = |file: &[u8]| -> Vec<u8> {
            let mut out = file[..HEAD.min(file.len())].to_vec();
            let mut f = HEAD + SKIP;
            while f < file.len() {
                let e = ((f / PAGE + 1) * PAGE).min(file.len());
                out.extend_from_slice(&file[f..e]);
                f = e + SKIP;
            }
            out
        };
        let file = lay(&stream);
        assert!(
            file.len() > 8 * PAGE && unlay(&file) == stream,
            "premise: a file of several pages that is the stream's"
        );
        // What each reader opens a file's records to, and what it finds
        // past where they stop, every record found taken.
        let opened = |src: &LogStream<'_>| {
            let mut plain = PlainBuf::with(&[], 0).unwrap();
            let mut o = log.open_records(src, HEAD, NO_LINK, &mut plain).unwrap();
            let first = (plain.to_vec(), o.ends.clone());
            let mut found = 0;
            while log
                .open_past(src, &mut o, &mut |_| Ok(()), &mut plain, |_| Some(true))
                .unwrap()
            {
                found += 1;
            }
            (first, plain.to_vec(), o.ends, found)
        };
        let laid = LogStream::laid(&file, HEAD, PAGE, SKIP);
        assert_eq!(laid.len(), stream.len());
        assert_eq!(laid.all().as_ref(), stream.as_slice());
        for a in 0..stream.len() {
            for n in [1usize, 4, 12, 16, 150] {
                let b = (a + n).min(stream.len());
                let mut got = Vec::new();
                laid.extend(a, b, &mut |x| got.extend_from_slice(x));
                assert_eq!(got, stream[a..b], "the stream from {a} to {b}");
            }
            if a + 16 <= stream.len() {
                assert_eq!(laid.get::<16>(a), stream[a..a + 16], "sixteen bytes at {a}");
            }
        }
        let whole = opened(&laid);
        assert_eq!(whole, opened(&LogStream::whole(&stream)));
        assert_eq!((&whole.0 .0, &whole.0 .1), (&want, &ends), "every record");
        // Cut at every length.
        for cut in 0..file.len() {
            let f = &file[..cut];
            let flat = unlay(f);
            let src = LogStream::laid(f, HEAD, PAGE, SKIP);
            assert_eq!(src.len(), flat.len(), "cut at {cut}: the stream's length");
            if cut < HEAD {
                continue;
            }
            assert_eq!(src.all().as_ref(), flat.as_slice(), "cut at {cut}");
            assert_eq!(
                opened(&src),
                opened(&LogStream::whole(&flat)),
                "cut at {cut}"
            );
        }
        // A bit of any byte of the records changed.
        let mut moved = 0;
        for at in HEAD..stream.len() {
            let mut bad = stream.clone();
            bad[at] ^= 1 << (at % 8);
            let bad_file = lay(&bad);
            let got = opened(&LogStream::laid(&bad_file, HEAD, PAGE, SKIP));
            assert_eq!(got, opened(&LogStream::whole(&bad)), "byte {at}");
            moved += usize::from(got != whole);
        }
        assert_eq!(moved, stream.len() - HEAD, "premise: every change is seen");
        // The second record's length changed: no chain of lengths leads
        // on from it, and the third is found by its nonce, with every
        // record behind it.
        let mut bad = stream.clone();
        bad[ends[0].1 as usize + 1] ^= 0x40;
        let bad_file = lay(&bad);
        let got = opened(&LogStream::laid(&bad_file, HEAD, PAGE, SKIP));
        assert_eq!(got.0 .1.len(), 1, "the first record alone opens in order");
        assert_eq!(got.3, 1, "one look past the changed record finds the rest");
        assert_eq!(
            got.2.len(),
            sizes.len() - 1,
            "every record but the changed one"
        );
        assert_eq!(got.2.last().unwrap().1, stream.len() as u64);
    }

    /// Nonces under one key never repeat, across the count's end too.
    #[test]
    #[cfg(feature = "cipher")]
    fn nonces_do_not_repeat() {
        let mut n = Nonces::new().unwrap();
        let (a, b) = (n.take().unwrap(), n.take().unwrap());
        assert_ne!(a, b);
        // One open's prefix, or, where the vDSO gives the kernel's
        // generator, one of each nonce's own.
        assert_eq!(a[..8] == b[..8], !crypt::vdso::present());
        n.next = u32::MAX;
        let last = n.take().unwrap();
        let after = n.take().unwrap();
        assert_eq!(last[8..], u32::MAX.to_le_bytes());
        assert_eq!(after[8..], 0u32.to_le_bytes());
        assert_ne!(
            last[..8],
            after[..8],
            "a spent count draws its eight bytes again"
        );
    }

    /// A child of a fork draws a prefix of its own before its first nonce:
    /// the parent's next nonce and the child's are not one nonce.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_forked_child_takes_no_nonce_its_parent_takes() {
        let mut n = Nonces::new().unwrap();
        let _ = n.take().unwrap();
        let mut fds = [0i32; 2];
        // SAFETY: a pipe into two descriptors of this array.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: the child takes a nonce, which draws from the generator
        // and allocates nothing, writes it and exits without unwinding.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork");
        if pid == 0 {
            let got = n.take().unwrap_or([0xff; NONCE]);
            // SAFETY: a write of the array to the pipe, and the exit.
            unsafe {
                libc::write(fds[1], got.as_ptr().cast(), NONCE);
                libc::_exit(0);
            }
        }
        let mine = n.take().unwrap();
        let mut theirs = [0u8; NONCE];
        let mut status = 0;
        // SAFETY: the write end closed, so that a child that dies before
        // its write ends the read; a read of the child's nonce into the
        // array, and a wait for the child.
        let read = unsafe {
            libc::close(fds[1]);
            let read = libc::read(fds[0], theirs.as_mut_ptr().cast(), NONCE);
            assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
            libc::close(fds[0]);
            read
        };
        assert!(
            libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
            "the child's status {status:#x}"
        );
        assert_eq!(read, NONCE as isize, "the child's nonce");
        assert_eq!(mine[8..], 1u32.to_le_bytes(), "the parent's count goes on");
        assert_ne!(mine, theirs, "the child took the parent's next nonce");
        assert_ne!(
            mine[..8],
            theirs[..8],
            "the child drew no prefix of its own"
        );
        assert_eq!(theirs[8..], 0u32.to_le_bytes());
    }

    /// A process copied twice past its own sight -- a virtual machine's
    /// snapshot resumed twice -- goes on in each copy from one count under
    /// the live log file's key. A copy of the process made by the system
    /// call itself, which runs no `fork` handler, as a snapshot runs none,
    /// stands for each: the premise, two copies whose platform says
    /// nothing seal a record under one nonce; and where the platform's
    /// generation moves, as the hypervisor's clock page moves it before a
    /// restored copy runs (the seam stands in for the page), each copy
    /// seals under a prefix of its own, drawn from the kernel's generator.
    #[cfg(not(supdb_emulated))]
    #[test]
    #[cfg(feature = "cipher")]
    fn a_state_resumed_twice_seals_under_nonces_of_its_own() {
        let real = dir("resume");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        // The counted nonces of a platform whose kernel gives no generator
        // in the vDSO: the vDSO's state is wiped at a copy the kernel makes,
        // which a snapshot's copy is not, so a copy made here stands for a
        // snapshot only where the count is all there is.
        COUNTED_ONLY.store(true, Ordering::Relaxed);
        let made = held.vault().log_begin(3, 5, 4, [0; TAG]);
        COUNTED_ONLY.store(false, Ordering::Relaxed);
        let (mut log, _) = made.unwrap();
        let mut out = Vec::with_capacity(1 << 12);
        log.seal_into(0, b"before the snapshot", &mut out).unwrap();
        // One copy of the process: in it the generation moved or not, one
        // record sealed, and its nonce sent back. Nothing in the copy
        // allocates or takes a lock: the copy has this thread alone.
        let mut copy = |moved: bool| -> [u8; NONCE] {
            let mut fds = [0i32; 2];
            // SAFETY: a pipe into an array of two descriptors.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            // SAFETY: the system call's own copy of the process, with the
            // child's signal and nothing else asked; the child below uses
            // what it holds and leaves by `_exit`.
            let pid = unsafe {
                libc::syscall(libc::SYS_clone, libc::SIGCHLD as libc::c_long, 0, 0, 0, 0)
            };
            assert!(pid >= 0, "clone: {}", Error::last_os_error());
            if pid == 0 {
                if moved {
                    GENERATION_SEAM.fetch_add(1, Ordering::Relaxed);
                }
                let ok = log.seal_into(64, b"after the resume", &mut out).is_ok();
                // SAFETY: a write of the nonce's bytes to the pipe, and the
                // copy's end.
                unsafe {
                    if ok {
                        libc::write(fds[1], out[4..4 + NONCE].as_ptr().cast(), NONCE);
                    }
                    libc::_exit(0);
                }
            }
            let mut nonce = [0u8; NONCE];
            // SAFETY: the parent's ends of the pipe and the child it made.
            unsafe {
                libc::close(fds[1]);
                assert_eq!(
                    libc::read(fds[0], nonce.as_mut_ptr().cast(), NONCE),
                    NONCE as isize,
                    "the copy sealed nothing"
                );
                libc::close(fds[0]);
                let mut st = 0;
                libc::waitpid(pid as libc::pid_t, &mut st, 0);
            }
            nonce
        };
        let (a, b) = (copy(false), copy(false));
        assert_eq!(
            a, b,
            "the premise: two copies the platform says nothing of seal under one nonce"
        );
        let (c, d) = (copy(true), copy(true));
        assert_ne!(c, d, "two resumed copies sealed under one nonce");
        assert_ne!(c[..8], a[..8], "a resumed copy kept the prefix");
        drop(held);
        let _ = std::fs::remove_dir_all(&real);
    }

    /// The hypervisor's clock page read as the kernel's driver lays it
    /// out: a page that says it is one, by its magic, mapped, and its
    /// disruption marker read where it moves; a page that does not, and
    /// a path with none, are no generation. A file laid out as the page
    /// stands in for the device, which this machine's kernel has no
    /// driver for.
    #[test]
    #[cfg(feature = "cipher")]
    fn the_clock_page_is_read_where_it_says_it_is_one() {
        let d = dir("vmclock");
        let page = d.join("vmclock0");
        let mut bytes = vec![0u8; 4096];
        bytes[..4].copy_from_slice(&VMCLOCK_MAGIC.to_le_bytes());
        bytes[VMCLOCK_DISRUPTION..VMCLOCK_DISRUPTION + 8].copy_from_slice(&5u64.to_le_bytes());
        std::fs::write(&page, &bytes).unwrap();
        let p = vmclock_page(&page).expect("a page that says it is one");
        assert_eq!(vmclock_marker(p), 5);
        bytes[VMCLOCK_DISRUPTION..VMCLOCK_DISRUPTION + 8].copy_from_slice(&6u64.to_le_bytes());
        {
            use std::os::unix::fs::FileExt;
            OsFile::options()
                .write(true)
                .open(&page)
                .unwrap()
                .write_all_at(&bytes[VMCLOCK_DISRUPTION..VMCLOCK_DISRUPTION + 8], 16)
                .unwrap();
        }
        assert_eq!(vmclock_marker(p), 6, "the marker read where it moves");
        bytes[0] ^= 1;
        std::fs::write(d.join("other"), &bytes).unwrap();
        assert!(vmclock_page(&d.join("other")).is_none(), "another magic");
        assert!(vmclock_page(&d.join("none")).is_none(), "no page");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The cache is made before the marker is written: a creation whose cache
    /// is refused its thread leaves the directory with nothing in it.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_creation_with_no_evictor_writes_no_marker() {
        let real = dir("no-evictor");
        pager::REFUSE_EVICTOR.set(true);
        assert!(Vault::create(&real, &cipher(1)).is_err());
        assert!(!pager::REFUSE_EVICTOR.get(), "the premise: refused");
        assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&real);
    }

    /// A slot's place reads back as it was written, with each of its flags,
    /// and bytes no place is written as are none: another flag, or a place
    /// that says it is not one beside bytes that are not zeroes.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_place_reads_back_and_bytes_no_place_has_are_refused() {
        assert_eq!(place_of(&place_bytes(None)), Some(None));
        let mut n = 0;
        for own in [None, Some([3; TAG])] {
            for (exact, synced) in [(false, false), (false, true), (true, false), (true, true)] {
                let p = Place {
                    id: 0x0102_0304_0506_0708,
                    own,
                    at: 0x1112_1314_1516_1718,
                    tag: [5; TAG],
                    exact,
                    synced,
                };
                let b = place_bytes(Some(&p));
                assert_eq!(place_of(&b), Some(Some(p)));
                for flag in [1, 0x10, 0x20, 0x40] {
                    let mut bad = b;
                    bad[0] |= flag;
                    assert_eq!(place_of(&bad), None, "flag {flag:#x} of {p:?}");
                    n += 1;
                }
                let mut bad = b;
                bad[0] &= !PLACE_SAID;
                assert_eq!(place_of(&bad), None, "no place, and bytes of one: {p:?}");
            }
        }
        assert_eq!(n, 32);
    }

    /// The place a slot says is the last noted at what it covers or below,
    /// exact only where it was noted there and as exact: from one noted
    /// below, records the slot covers stand behind it. What lies below the
    /// place the last slot said is let go.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_slot_says_the_last_place_at_what_it_covers_or_below() {
        let place = |at: u64, exact: bool| Place {
            id: 1,
            own: Some([3; TAG]),
            at,
            tag: [5; TAG],
            exact,
            synced: false,
        };
        let mut p = Places::default();
        for (seq, exact) in [(5, true), (9, false), (12, true)] {
            p.at.insert(seq, place(seq * 100, exact));
        }
        assert_eq!(p.of(4), None);
        for (seq, at, exact) in [
            (5, 500, true),
            (7, 500, false),
            (9, 900, false),
            (12, 1200, true),
            (13, 1200, false),
        ] {
            assert_eq!(p.of(seq), Some(place(at, exact)), "{seq}");
        }
        assert_eq!(p.of_slot(9, 0), Some(place(900, false)));
        assert_eq!(
            p.of_slot(9, 0),
            Some(place(900, false)),
            "the same slot again"
        );
        assert_eq!(p.of(5), None, "below what the last slot covers");
        assert_eq!(p.of_slot(12, 0), Some(place(1200, true)));
        assert_eq!(p.of_slot(12, 0).map(|p| p.at), Some(1200));
        assert_eq!(p.of(9), None);
        // A slot that needs a later file than the place's says the head of
        // that one, as exact as the place it stands for.
        let id = place(0, true).id;
        let head = |id| Place {
            id,
            ..place(48, false)
        };
        for later in 1..=3 {
            p.heads.insert(id + later, head(id + later));
        }
        let at = |id, exact| Place { exact, ..head(id) };
        assert_eq!(p.of_slot(12, id), Some(place(1200, true)));
        assert_eq!(p.of_slot(12, id + 2), Some(at(id + 2, true)));
        assert_eq!(p.of_slot(13, id + 2), Some(at(id + 2, false)));
        assert!(!p.heads.contains_key(&(id + 1)), "a file let go");
    }

    /// A record of a log file opens only behind the record it was sealed
    /// after: one of another life of the file, under the same key and at
    /// the same offset, is no record of a life whose record before it is
    /// another.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_log_record_opens_only_behind_the_one_it_was_sealed_after() {
        let real = dir("chained-records");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        let v = held.vault();
        let (mut enc, _) = v.log_begin(3, 1, 1, NO_LINK).unwrap();
        let mut life = |second: &[u8]| {
            enc.resume_after(NO_LINK);
            let mut file = Vec::new();
            for plain in [&b"first"[..], second, b"third"] {
                let mut r = Vec::new();
                enc.seal_into(file.len() as u64, plain, &mut r).unwrap();
                file.extend_from_slice(&r);
            }
            file
        };
        let (a, b) = (life(b"one life"), life(b"another!"));
        let third = a.len() - (RECORD_HEAD + 5 + TAG);
        let opened = |file: &[u8]| {
            let mut plain = PlainBuf::with(&[], file.len()).unwrap();
            let o = enc
                .open_records(&LogStream::whole(file), 0, NO_LINK, &mut plain)
                .unwrap();
            (o.stop, plain.to_vec())
        };
        assert_eq!(opened(&b), (b.len(), b"firstanother!third".to_vec()));
        let spliced = [&b[..third], &a[third..]].concat();
        assert_eq!(opened(&spliced), (third, b"firstanother!".to_vec()));
        drop(held);
        let _ = std::fs::remove_dir_all(&real);
    }

    /// A cache that follows the platform's room is counted with the others
    /// that do for as long as it is read through: past its store's close, by
    /// a handle, whose evictor goes on, and no longer.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_cache_a_handle_outlives_its_store_through_is_a_follower_until_it_goes() {
        let real = dir("left-follower");
        let c = cipher(1);
        let held = Vault::create(&real, &c).unwrap();
        assert!(held.vault().follows(), "the premise: it follows the room");
        let p = held.vault().pager().clone();
        let counted = || followers().iter().filter(|f| Arc::ptr_eq(f, &p)).count();
        assert_eq!(counted(), 1);
        p.enter();
        drop(held);
        assert_eq!(counted(), 1, "dropped from the count under a handle");
        p.leave();
        assert_eq!(counted(), 0, "counted with nobody reading through it");
        let _ = std::fs::remove_dir_all(&real);
    }

    /// The cache of a store closed under a handle is its parent's in a child
    /// the process forked: the child counts no cache among those that share
    /// its room, and the parent counts it as before.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_forked_child_follows_no_cache_its_parent_left_under_a_handle() {
        let real = dir("left-forked");
        // A `fork` is watched for from the first that asks: an open in a
        // process that keeps stores, and here, where none may have been, a
        // run of nonces.
        drop(Nonces::new().unwrap());
        let held = Vault::create(&real, &cipher(1)).unwrap();
        assert!(held.vault().follows(), "the premise: it follows the room");
        let p = held.vault().pager().clone();
        p.enter();
        drop(held);
        let counted = || followers().iter().filter(|f| Arc::ptr_eq(f, &p)).count();
        assert_eq!(counted(), 1, "the premise: on the list under a handle");
        // SAFETY: the child asks for the door's lists, whose locks the fork
        // left free (`hold_registered`), and leaves by `_exit`, or by the
        // alarm's signal where a lock was not free.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork");
        if pid == 0 {
            // SAFETY: as above.
            unsafe { libc::alarm(20) };
            let n = followers().len().min(99) as i32;
            // SAFETY: as above.
            unsafe { libc::_exit(n) };
        }
        let mut status = 0;
        // SAFETY: a wait for the child just made.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert_eq!(status, 0, "the child follows a cache of its parent's");
        assert_eq!(counted(), 1, "the parent's own count");
        p.leave();
        let _ = std::fs::remove_dir_all(&real);
    }

    /// Memory for a key refused, with the key's wrap whole, is the memory's
    /// error and says nothing of the wrap, which opens at the next ask.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_keys_memory_refused_is_no_word_on_its_wrap() {
        let real = dir("no-memory");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        let v = held.vault();
        let key = Key::draw().unwrap();
        let w = v.wrap_v2(b"of", &key).unwrap();
        // The cipher this form opens under is made, so the key's own memory
        // is what the next piece is for.
        assert!(v.unwrap(b"of", w.bytes()).unwrap().is_some());
        pager::secret::REFUSED.set(true);
        match v.unwrap(b"of", w.bytes()) {
            Err(e) => assert_eq!(e.raw_os_error(), Some(libc::ENOMEM), "{e}"),
            Ok(k) => panic!("answered of the wrap: a key {}", k.is_some()),
        }
        assert!(!pager::secret::REFUSED.get(), "the premise: refused");
        let back = v.unwrap(b"of", w.bytes()).unwrap().expect("a wrap opens");
        assert_eq!(back.bytes(), key.bytes());
        let _ = std::fs::remove_dir_all(&real);
    }

    /// A wrap under the store's key draws a salt of its own and is sealed
    /// under the key derived from it, not under the store's key itself:
    /// two wraps of one key share no salt, neither opens under the store's
    /// own key as v0.1.0 sealed its wraps, and each opens as itself. So
    /// does a slot.
    #[test]
    #[cfg(feature = "cipher")]
    fn a_wrap_draws_a_salt_of_its_own_and_is_sealed_under_its_derived_key() {
        let real = dir("salted");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        let v = held.vault();
        let key = Key::draw().unwrap();
        let (a, b) = (v.wrap(b"of", &key).unwrap(), v.wrap(b"of", &key).unwrap());
        assert_eq!(a.bytes().len(), WRAPPED);
        assert_ne!(a.bytes()[..SALT], b.bytes()[..SALT], "two wraps, one salt");
        for w in [a, b] {
            let back = v.unwrap(b"of", w.bytes()).unwrap().expect("a wrap opens");
            assert_eq!(back.bytes(), key.bytes());
            assert!(
                unseal_key(v.store_v2().unwrap(), b"of", &w.bytes()[SALT..])
                    .unwrap()
                    .is_none(),
                "a wrap sealed under the store's key itself"
            );
            assert!(v.unwrap(b"another", w.bytes()).unwrap().is_none());
        }
        let slot = v.seal_store(b"slot", b"a slot's bytes").unwrap();
        assert!(unseal(v.store_v2().unwrap(), b"slot", &slot[SALT..])
            .unwrap()
            .is_none());
        assert_eq!(
            v.unseal_store(b"slot", &slot).unwrap().unwrap().0,
            b"a slot's bytes"
        );
        drop(held);
        let _ = std::fs::remove_dir_all(&real);
    }

    /// Where the kernel gives its generator in the vDSO, each log record's
    /// nonce draws its eight bytes from it afresh, the count behind them
    /// going on: two records of one open share no prefix, and their counts
    /// follow each other. Where it does not (a kernel before 6.11), the
    /// prefix is the open's and the count alone moves.
    #[cfg(all(
        not(supdb_emulated),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    #[cfg(feature = "cipher")]
    fn a_log_record_draws_its_nonce_from_the_vdso_where_the_kernel_gives_one() {
        let fast = crypt::vdso::present();
        eprintln!("the vDSO gives getrandom: {fast}");
        let real = dir("vdso");
        let held = Vault::create(&real, &cipher(1)).unwrap();
        let (mut log, _) = held.vault().log_begin(3, 5, 4, [0; TAG]).unwrap();
        let mut out = Vec::new();
        let mut nonces = Vec::new();
        for i in 0..4u64 {
            log.seal_into(i * 64, b"a record", &mut out).unwrap();
            nonces.push(<[u8; NONCE]>::try_from(&out[4..4 + NONCE]).unwrap());
        }
        for w in nonces.windows(2) {
            assert_eq!(w[0][..8] == w[1][..8], !fast, "a record's prefix");
            let c = |n: &[u8; NONCE]| u32::from_le_bytes(n[8..].try_into().unwrap());
            assert_eq!(c(&w[1]), c(&w[0]) + 1, "the count goes on");
        }
        drop(held);
        let _ = std::fs::remove_dir_all(&real);
    }

    /// The door's question of a thread held to firing (`door`): a thread
    /// named as the store's names its threads that maps a file with no
    /// count is refused by its name and by what it did; the same thread
    /// with the count said is let through for the guard's life and
    /// refused again past it; and a thread of any other name is none of
    /// the count's business.
    #[test]
    #[cfg(debug_assertions)]
    fn a_stores_thread_at_the_door_with_no_count_is_refused_by_name() {
        let dir = crate::scratch::path("door");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a-file");
        std::fs::write(&path, b"what a thread maps").unwrap();
        let at_the_door = |name: &str, body: fn(&Path)| {
            let p = path.clone();
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || body(&p))
                .unwrap()
                .join()
                .map_err(|e| {
                    e.downcast_ref::<String>()
                        .cloned()
                        .unwrap_or_else(|| "a panic with no words".into())
                })
        };
        let said = at_the_door("supdb-x", |p| {
            let _ = map(p);
        })
        .expect_err("a thread of the store's with no count mapped a file");
        assert!(
            said.contains("the thread supdb-x is a store's and maps a file with no count"),
            "{said}"
        );
        let said = at_the_door("supdb-x", |p| {
            let _ = open(p).unwrap().sync_data();
        })
        .expect_err("a thread of the store's with no count opened a file");
        assert!(
            said.contains("supdb-x is a store's and opens a file"),
            "{said}"
        );
        at_the_door("supdb-x", |p| {
            let counted = counted("a test's");
            map(p).unwrap();
            open(p).unwrap().sync_data().unwrap();
            drop(counted);
        })
        .expect("counted, it is let through");
        let said = at_the_door("supdb-x", |p| {
            drop(counted("a test's, dropped at once"));
            let _ = map(p);
        })
        .expect_err("a count dropped before the door");
        assert!(
            said.contains("supdb-x is a store's and maps a file"),
            "{said}"
        );
        at_the_door("a-callers-thread", |p| {
            map(p).unwrap();
        })
        .expect("a thread of another name is the caller's");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Every sync and barrier this module makes answers its failure marked
/// (`SyncFailed`), of the failure's kind, so that whoever hears it keeps it
/// (`Db::lost`): held to a file whose fsync fails at each, `/dev/null`,
/// whose fsync and fdatasync answer `EINVAL` as a device's error would
/// answer `EIO`. And a rewording keeps the mark, and gives none to an
/// error that had none (`context`).
#[cfg(all(test, target_os = "linux"))]
mod sync_marks {
    use super::*;

    fn marked(r: Result<()>, what: &str) {
        let e = r.expect_err(what);
        assert!(is_sync_failure(&e), "{what}: answered unmarked: {e}");
        assert_eq!(
            e.kind(),
            ErrorKind::InvalidInput,
            "{what}: of its kind: {e}"
        );
    }

    /// Over a plain file whose filesystem syncs none, which Linux's `/proc`
    /// holds.
    #[cfg(target_os = "linux")]
    #[test]
    fn every_sync_answers_its_failure_marked() {
        let none = Path::new("/proc/self/comm");
        let f = open(none).unwrap();
        marked(f.sync_data(), "File::sync_data");
        marked(f.sync_data_at(none), "File::sync_data_at");
        marked(f.sync_all(), "File::sync_all");
        marked(f.plain().sync_data(), "Plain::sync_data");
        marked(f.plain().sync_data_at(none, 0), "Plain::sync_data_at");
        marked(sync_slot(&f, none, None), "sync_slot");
        marked(sync_file(none), "sync_file");
        marked(sync_dir(none), "sync_dir");
        marked(watch(none).unwrap().sync_data(), "Watch::sync_data");
        marked(hold_dir(none).unwrap().sync(), "HeldDir::sync");
    }

    #[test]
    fn a_reworded_failed_sync_keeps_its_mark_and_kind() {
        let e = context(
            sync_failed(Error::from(ErrorKind::StorageFull)),
            "compact finish",
        );
        assert!(is_sync_failure(&e), "{e}");
        assert_eq!(e.kind(), ErrorKind::StorageFull);
        assert!(e.to_string().starts_with("compact finish: "), "{e}");
        let again = sync_failed(e);
        assert!(is_sync_failure(&again), "marked once, and still");
        let plain = context(Error::from(ErrorKind::StorageFull), "compact finish");
        assert!(
            !is_sync_failure(&plain),
            "a write's failure is not a sync's: {plain}"
        );
    }
}
