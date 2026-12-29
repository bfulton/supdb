//! An encrypted object, read through the `Bytes` seam.
//!
//! A supdb file is published and read where the writer does not control the
//! storage: a bucket, a CDN, a copy on somebody's disk. This module wraps a
//! finished file in an envelope that hides its bytes and refuses any change
//! to them, and reads the envelope back as a byte source: `Encrypted` is a
//! `Bytes`, so `Blob::open(Encrypted::open(src, key)?)` and `SparseBlob` read
//! an encrypted object with nothing in the format or the readers changed.
//!
//! This is for a file that is finished and goes somewhere. A live store
//! takes a key one of two other ways (`crate::Encryption`): the kernel
//! encrypts its directory and its reads stay borrows from the page cache,
//! or the store seals what it writes under the caller's cipher, as
//! envelopes of this kind, and holds its plaintext in memory.
//!
//! The cipher is the caller's. The crate ships none: `Aead` is the hook, any
//! authenticated cipher with a twelve-byte nonce and a sixteen-byte tag fits
//! it (AES-GCM, ChaCha20-Poly1305), and `examples/crypt.rs` is the adapter
//! for one. The envelope's layout, its nonces and what each tag covers are
//! defined here, because that is the part a caller gets wrong alone.
//!
//! ## The envelope
//!
//! ```text
//! 0      header, 48 bytes     magic, version, chunk shift, plaintext length,
//!                             object id, key id
//! 48     zeroes to 4096
//! 4096   chunk 0              ciphertext of plaintext [0, P), then its tag
//! + S    chunk 1              ciphertext of plaintext [P, 2P), then its tag
//! ...                         the last chunk holds what is left
//! ```
//!
//! `S` is `1 << chunk_shift` stored bytes, a chunk's ciphertext and its tag
//! together, and `P`, the plaintext in a chunk, is `S` less the tag. At the
//! default shift a stored chunk is a page and starts on one, so a read of
//! one chunk faults one page of the stored object, as the same read of the
//! plain file would: laid out the other way, whole pages of plaintext with a
//! tag after each, every chunk would lie across two. A range of plaintext is
//! a range of whole chunks, so a reader that fetches by range fetches
//! `Header::stored_range` of what it was going to read, one contiguous span.
//! An object of no bytes still has one chunk, of no bytes and one tag, so
//! that every envelope carries a tag over its header.
//!
//! Each chunk is encrypted on its own under nonce `p || chunk index`, where
//! `p` is the first eight bytes of the SHA-256 of the object's sixteen-byte
//! id. Its associated data is the 48-byte header and then the context: the
//! caller's name for which object this is (`encrypt_for`), a path, a URL, a
//! kind and a number, which the envelope does not store and a reader names
//! again to open it (`Encrypted::open_for`). What that refuses:
//!
//! - a changed byte anywhere, in the header or in a chunk (the zeroes after
//!   the header are under no tag, and are checked to be zeroes);
//! - a chunk moved to another position, since the index is in its nonce;
//! - a chunk of another object, since the object's id is in both;
//! - an object cut short or grown, since the plaintext length is in the
//!   header every tag covers, and the stored length must be what the header
//!   implies;
//! - another object's envelope under the same key, served whole in this
//!   one's place, where the two were written under different contexts and
//!   the reader names the one it wants.
//!
//! What it does not refuse is an envelope served in place of another that
//! was written under the same context: an older version of one object, or
//! any object where the writer and reader named none. Nothing inside an
//! object says which is the newest; a caller that needs that puts the
//! version in the context, or names the object by it.
//!
//! The header names the layout's version, and an envelope of any other is
//! refused by it.
//!
//! ## Keys and ids
//!
//! A nonce must never repeat under one key. The eight bytes drawn from the
//! id are what keep two objects' nonces apart, so two ids collide there
//! only by chance, whatever their shape: one object's number and its
//! version, which share their first eight bytes, are as far apart as two
//! ids drawn at random. `encrypt` draws the id from the operating system.
//! One key stays within the usual bound for random nonces (a collision
//! chance of two to the minus thirty-two) for some ninety thousand objects;
//! a caller with more rotates keys, or derives a key per object from the
//! sixteen-byte id, which `Header::read` gives before any key is needed.
//! `key_id` is the caller's word for which key an object is under, stored in
//! the clear and covered by every tag.
//!
//! "By chance" is of ids nobody chose to collide: eight bytes of SHA-256 are
//! found to collide in some two to the thirty-two hashes, so a caller who
//! takes ids from someone else draws them itself, or keys their objects
//! apart.
//!
//! ## What a read costs
//!
//! By default a reader keeps what it decrypts. A chunk is decrypted at the
//! first read that touches it, into an anonymous mapping the plaintext's
//! length, and from then on it is lent as a mapping lends (`slice_at`): a
//! `Blob` over the reader borrows its index out of it and copies nothing,
//! and a read of a chunk already kept costs what the same read of the plain
//! file costs. The price is the first touch, which runs at the cipher's
//! rate and the kernel's for a fresh page, and the memory: the plaintext
//! touched, up to the whole object, held until the reader drops and not the
//! kernel's to reclaim. The stored object's own pages are, as any mapped
//! file's.
//!
//! `ReadOptions::keep_bytes` bounds that. Past the bound, and at zero, a
//! read decrypts the chunks its range touches and copies out the part
//! asked for, with the thread's last few chunks remembered, so that a walk
//! decrypts each chunk it crosses once: memory stays flat, and a point
//! read of a value in a block costs a chunk or two's decryption, which is
//! why the default chunk is the smallest that is a page. That is the
//! reader for an object larger than memory.
//!
//! The cipher is most of a first touch, and implementations of one cipher
//! differ several times over: `examples/crypt_cost.rs` prints the rate of
//! the one it links and what every read costs beside the same read with no
//! envelope.
//!
//! Plaintext is never handed out unverified: a chunk whose tag does not
//! match is an error, the caller's buffer is zeroed, and the chunk is not
//! kept.

// The door (scripts/door/clippy.toml, tests/data/door.txt): an envelope's id from /dev/urandom, and
// the reader's anonymous plaintext mapping.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

use crate::bytes::{short, Bytes};
use std::cell::Cell;
use std::io::{Error, ErrorKind, Result, Write};
use std::sync::atomic::{AtomicU64, Ordering};

/// The nonce an `Aead` takes, in bytes.
pub const NONCE: usize = 12;
/// The tag an `Aead` makes, in bytes.
pub const TAG: usize = 16;

/// The smallest and the largest chunk a header may name, as shifts: half a
/// kilobyte to sixteen megabytes. The upper bound is what a hostile header
/// can make a reader allocate.
pub const MIN_CHUNK_SHIFT: u32 = 9;
/// The largest chunk a header may name, as a shift (`MIN_CHUNK_SHIFT`).
pub const MAX_CHUNK_SHIFT: u32 = 24;
/// The chunk `EncryptOptions::default` writes: four kilobytes stored, a
/// page, so that a read of one chunk faults one page of the stored object
/// and a reader that keeps nothing decrypts no more than a page for a read
/// inside one, at four tenths of a percent of tags.
pub const DEFAULT_CHUNK_SHIFT: u32 = 12;

/// Where the first chunk starts in the stored object. The header is the
/// first `Header::LEN` bytes and zeroes follow it to here, so that with a
/// chunk of a page or more every chunk starts on a page of the file.
pub const DATA_START: u64 = 4096;

/// The piece `encrypt` hands its writer at a time.
const WRITE_PIECE: usize = 1 << 20;

const MAGIC: [u8; 8] = *b"supdbAE\0";
/// The version written, and the one read.
const VERSION: u32 = 2;

fn refused(msg: &str) -> Error {
    Error::new(ErrorKind::InvalidData, format!("supdb: {msg}"))
}

/// A caller's argument no envelope is made with (`ErrorKind::Refused`).
fn misuse(msg: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, format!("supdb: {msg}"))
}

/// An authenticated cipher, keyed: the caller's.
///
/// One instance is one key. Both calls work in place, and the tag travels
/// beside the buffer rather than inside it.
///
/// A cipher holds its key, and its key schedule, in its own value, and a
/// cipher that holds either anywhere else -- behind a pointer of its own,
/// in a buffer it allocated -- wipes it there where it is dropped. A store
/// under a cipher (`StoreCipher`) places each cipher it is given or makes
/// in memory left out of core files and swap, and zeroes that memory where
/// the cipher is dropped: that reaches the value and nothing it points to.
pub trait Aead {
    /// Encrypt `buf` in place under `nonce`, bind `aad` to it, and return
    /// the tag over both.
    ///
    /// A cipher that cannot encrypt panics, having no error to answer. A
    /// store under it takes that as the failure of what it was writing: a
    /// commit whose record it was answers it and drops its batch, as where
    /// the device refuses the write.
    fn encrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8]) -> [u8; TAG];

    /// Verify `tag` over `aad` and `buf` and decrypt `buf` in place. `false`
    /// when the tag does not match, with `buf` left in any state: the caller
    /// here discards it.
    ///
    /// A cipher that cannot decrypt panics. A store under it catches that and
    /// answers an error that carries the panic's words. In a read of a
    /// segment or an index the failure is kept, as a tag that does not match
    /// is: every call of the store answers it until the store is opened
    /// again. An `open` it happens in is refused.
    #[must_use]
    fn decrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8], tag: &[u8; TAG]) -> bool;
}

impl<A: Aead + ?Sized> Aead for &A {
    fn encrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8]) -> [u8; TAG] {
        (**self).encrypt(nonce, aad, buf)
    }
    fn decrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8], tag: &[u8; TAG]) -> bool {
        (**self).decrypt(nonce, aad, buf, tag)
    }
}

/// What wraps a store's key under the caller's: a key service, or a cipher
/// under the caller's own key.
///
/// A store under a cipher (`StoreCipher`) hands this its key, thirty-two
/// bytes, to wrap where the store is made and where its marker is written
/// again, and the wrap back to unwrap where the store is opened: a few
/// calls in the store's life, so a service can be slow or elsewhere. Both
/// bind `context`, the marker's head (the store's id, the caller's name for
/// the key), and the wrap is whatever the service gives, of up to four
/// kilobytes, kept in the marker as given.
///
/// A service that cannot answer -- unreachable, refusing, out of quota --
/// says so with an error, and the store's `create`, `open` or rewrap
/// answers it, in words that name the step, with the directory as it was.
/// A wrap that does not open under this key, or was changed, is
/// `Ok(false)`, which the store answers as a key that is wrong. A panic of
/// either call is caught, and answered as such an error is.
///
/// Every `Aead` is one: it wraps by sealing the key under a nonce drawn
/// from the operating system, `nonce | ciphertext | tag`, with `context`
/// as the associated data.
pub trait KeyWrap {
    /// `key` wrapped, bound to `context`.
    fn wrap(&self, key: &[u8], context: &[u8]) -> std::io::Result<Vec<u8>>;

    /// `wrapped` opened into `out`, which is the key's length, where it is
    /// a wrap this key made bound to `context`: `Ok(false)` where it is
    /// not, with `out` in any state, which the store zeroes.
    fn unwrap(&self, wrapped: &[u8], context: &[u8], out: &mut [u8]) -> std::io::Result<bool>;
}

#[cfg(unix)]
impl<A: Aead + ?Sized> KeyWrap for A {
    fn wrap(&self, key: &[u8], context: &[u8]) -> std::io::Result<Vec<u8>> {
        let mut nonce = [0u8; NONCE];
        random(&mut nonce)?;
        // Zeroed where the cipher panics, which may leave the key as it was.
        let mut out = Wiped(Vec::with_capacity(NONCE + key.len() + TAG));
        out.0.extend_from_slice(&nonce);
        out.0.extend_from_slice(key);
        let tag = self.encrypt(&nonce, context, &mut out.0[NONCE..]);
        out.0.extend_from_slice(&tag);
        Ok(std::mem::take(&mut out.0))
    }

    fn unwrap(&self, wrapped: &[u8], context: &[u8], out: &mut [u8]) -> std::io::Result<bool> {
        if wrapped.len() != NONCE + out.len() + TAG {
            return Ok(false);
        }
        let nonce: [u8; NONCE] = wrapped[..NONCE].try_into().unwrap();
        let tag: [u8; TAG] = wrapped[NONCE + out.len()..].try_into().unwrap();
        out.copy_from_slice(&wrapped[NONCE..NONCE + out.len()]);
        Ok(self.decrypt(&nonce, context, out, &tag))
    }
}

/// An envelope's header: everything about it that is not ciphertext.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    chunk_shift: u32,
    plain_len: u64,
    id: [u8; 16],
    key_id: u64,
    /// The first eight bytes of every chunk's nonce, drawn from the id
    /// (`Header::nonce`).
    prefix: [u8; 8],
}

impl Header {
    /// The header's length in the stored object, and the first bytes a
    /// reader needs of one.
    pub const LEN: usize = 48;

    /// A header for `plain_len` bytes of plaintext in stored chunks of
    /// `1 << chunk_shift`. A shift outside `MIN_CHUNK_SHIFT..=MAX_CHUNK_SHIFT`
    /// and a length whose chunks a thirty-two-bit index cannot count are
    /// answered [`crate::ErrorKind::Refused`].
    pub fn new(
        plain_len: u64,
        chunk_shift: u32,
        id: [u8; 16],
        key_id: u64,
    ) -> crate::Result<Header> {
        Header::made(plain_len, chunk_shift, id, key_id, misuse).map_err(crate::Error::from)
    }

    /// `new`, its refusals made by `no`: a caller's argument, or the bytes
    /// of a header read.
    fn made(
        plain_len: u64,
        chunk_shift: u32,
        id: [u8; 16],
        key_id: u64,
        no: impl Fn(&str) -> Error,
    ) -> Result<Header> {
        if !(MIN_CHUNK_SHIFT..=MAX_CHUNK_SHIFT).contains(&chunk_shift) {
            return Err(no(&format!(
                "an encrypted object's chunk shift is {chunk_shift}, outside \
                 {MIN_CHUNK_SHIFT}..={MAX_CHUNK_SHIFT}"
            )));
        }
        let mut prefix = [0u8; 8];
        prefix.copy_from_slice(&sha256(&id)[..8]);
        let h = Header {
            chunk_shift,
            plain_len,
            id,
            key_id,
            prefix,
        };
        // The index is the nonce's last four bytes, and the stored length
        // has to be a number.
        let too_long = || {
            no(&format!(
                "{plain_len} bytes is more than an encrypted object of chunk shift \
                 {chunk_shift} can hold"
            ))
        };
        if h.chunks() > 1 << 32 {
            return Err(too_long());
        }
        DATA_START
            .checked_add(plain_len)
            .and_then(|n| n.checked_add(h.chunks() * TAG as u64))
            .ok_or_else(too_long)?;
        Ok(h)
    }

    /// The header the first `Header::LEN` bytes of a stored object hold.
    /// One of another version than this build's is
    /// `crate::ErrorKind::Unsupported`, and any other that cannot be a
    /// header is damage.
    pub fn parse(bytes: &[u8]) -> crate::Result<Header> {
        let Some(b) = bytes.get(..Header::LEN) else {
            return Err(crate::Error::from(refused(
                "too short to be an encrypted object",
            )));
        };
        if b[..8] != MAGIC {
            return Err(crate::Error::from(refused(
                "not an encrypted object: the magic does not match",
            )));
        }
        let u32_at = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let u64_at = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        let version = u32_at(8);
        if version != VERSION {
            return Err(crate::Error::from(Error::new(
                ErrorKind::Unsupported,
                format!(
                    "supdb: an encrypted object of version {version}; this reader reads \
                     version {VERSION}"
                ),
            )));
        }
        Header::made(
            u64_at(16),
            u32_at(12),
            b[24..40].try_into().unwrap(),
            u64_at(40),
            refused,
        )
        .map_err(crate::Error::from)
    }

    /// The header of the object `src` holds, read without a key: what a
    /// caller that keeps several keys, or derives one per object, reads
    /// first.
    pub fn read<B: Bytes + ?Sized>(src: &B) -> crate::Result<Header> {
        let mut b = [0u8; Header::LEN];
        if src.len() < Header::LEN as u64 {
            return Err(crate::Error::from(refused(
                "too short to be an encrypted object",
            )));
        }
        src.read_at(0, &mut b)?;
        Header::parse(&b)
    }

    /// The header as it is stored, which is the first of what every tag
    /// covers (`Header::aad`).
    pub fn encode(&self) -> [u8; Header::LEN] {
        let mut b = [0u8; Header::LEN];
        b[..8].copy_from_slice(&MAGIC);
        b[8..12].copy_from_slice(&VERSION.to_le_bytes());
        b[12..16].copy_from_slice(&self.chunk_shift.to_le_bytes());
        b[16..24].copy_from_slice(&self.plain_len.to_le_bytes());
        b[24..40].copy_from_slice(&self.id);
        b[40..48].copy_from_slice(&self.key_id.to_le_bytes());
        b
    }

    /// The envelope's version, which is the one this build writes: a header
    /// of any other is refused where it is parsed.
    pub fn version(&self) -> u32 {
        VERSION
    }

    /// What every chunk's tag covers beside its bytes: the header as
    /// stored, and the context the caller named the object by, which is
    /// not stored.
    pub(crate) fn aad(&self, context: &[u8]) -> Vec<u8> {
        let mut a = Vec::with_capacity(Header::LEN + context.len());
        a.extend_from_slice(&self.encode());
        a.extend_from_slice(context);
        a
    }

    /// The plaintext's length.
    pub fn plain_len(&self) -> u64 {
        self.plain_len
    }

    /// The plaintext bytes a chunk holds, all but the last: the stored
    /// chunk less its tag.
    pub fn chunk_len(&self) -> usize {
        (1 << self.chunk_shift) - TAG
    }

    /// A chunk's bytes in the stored object, ciphertext and tag: all but
    /// the last chunk's.
    pub fn stored_chunk(&self) -> usize {
        1 << self.chunk_shift
    }

    /// The stored chunk's size, as a shift.
    pub fn chunk_shift(&self) -> u32 {
        self.chunk_shift
    }

    /// The object's id: random, unique to this envelope, and the salt for a
    /// caller that derives a key per object.
    pub fn id(&self) -> &[u8; 16] {
        &self.id
    }

    /// The caller's word for which key the object is under.
    pub fn key_id(&self) -> u64 {
        self.key_id
    }

    /// How many chunks the object has: one at least.
    pub fn chunks(&self) -> u64 {
        self.plain_len.div_ceil(self.chunk_len() as u64).max(1)
    }

    /// The stored object's length: the header's page, the plaintext's bytes
    /// and a tag a chunk.
    pub fn stored_len(&self) -> u64 {
        DATA_START + self.plain_len + self.chunks() * TAG as u64
    }

    /// How many leading bytes of the stored object `Encrypted::open` reads:
    /// the header's page and the first chunk.
    pub fn open_probe(&self) -> u64 {
        self.stored_off(0) + (self.chunk_plain_len(0) + TAG) as u64
    }

    /// The stored bytes a read of `len` plaintext bytes at `off` touches, as
    /// an offset and a length: the whole chunks the range lies in, tags
    /// included. Nothing for an empty range or one past the plaintext.
    pub fn stored_range(&self, off: u64, len: u64) -> (u64, u64) {
        let Some(end) = off.checked_add(len).filter(|&e| e <= self.plain_len) else {
            return (0, 0);
        };
        if len == 0 {
            return (0, 0);
        }
        let per = self.chunk_len() as u64;
        let (first, last) = (off / per, (end - 1) / per);
        let lo = self.stored_off(first);
        let hi = self.stored_off(last) + (self.chunk_plain_len(last) + TAG) as u64;
        (lo, hi - lo)
    }

    /// Where a chunk's ciphertext starts in the stored object.
    pub(crate) fn stored_off(&self, chunk: u64) -> u64 {
        DATA_START + (chunk << self.chunk_shift)
    }

    /// Where a chunk's plaintext starts in the plaintext.
    fn plain_off(&self, chunk: u64) -> u64 {
        chunk * self.chunk_len() as u64
    }

    /// A chunk's plaintext length: the chunk size, or what is left.
    fn chunk_plain_len(&self, chunk: u64) -> usize {
        (self.plain_len - self.plain_off(chunk)).min(self.chunk_len() as u64) as usize
    }

    /// A chunk's nonce: eight bytes drawn from the whole id, the first
    /// eight of its SHA-256, then the chunk's index.
    pub(crate) fn nonce(&self, chunk: u64) -> [u8; NONCE] {
        let mut n = [0u8; NONCE];
        n[..8].copy_from_slice(&self.prefix);
        // `new` held the chunk count to what four bytes index.
        n[8..].copy_from_slice(&(chunk as u32).to_le_bytes());
        n
    }
}

/// SHA-256 (FIPS 180-4) of `data`: what an envelope draws its nonces'
/// first eight bytes from, the id hashed whole. Here rather than a
/// dependency, for sixteen bytes an envelope, and held to the standard's
/// vectors (the tests) and to WebCrypto's digest (`web/crypt.mjs`, through
/// `tests/data/crypt-v2.bin`).
fn sha256(data: &[u8]) -> [u8; 32] {
    let mut s = Sha256::new();
    s.update(data);
    s.finish()
}

/// SHA-256 taken a piece at a time, on the stack and nowhere else: what
/// HMAC is built on (`hmac_sha256`), whose state holds bytes derived from a
/// key, so nothing of it is copied to the heap, and it is zeroed where it
/// is finished.
pub(crate) struct Sha256 {
    h: [u32; 8],
    block: [u8; 64],
    /// Bytes in `block`.
    n: usize,
    /// Bytes taken.
    len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    pub(crate) fn new() -> Sha256 {
        Sha256 {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            block: [0; 64],
            n: 0,
            len: 0,
        }
    }

    pub(crate) fn update(&mut self, mut data: &[u8]) {
        self.len = self.len.wrapping_add(data.len() as u64);
        while !data.is_empty() {
            let take = (64 - self.n).min(data.len());
            self.block[self.n..self.n + take].copy_from_slice(&data[..take]);
            self.n += take;
            data = &data[take..];
            if self.n == 64 {
                self.compress();
                self.n = 0;
            }
        }
    }

    /// The digest, and the state zeroed.
    pub(crate) fn finish(mut self) -> [u8; 32] {
        // A one bit, zeroes to 56 bytes past a block's start, and the
        // message's length in bits.
        let bits = self.len.wrapping_mul(8);
        self.block[self.n] = 0x80;
        self.n += 1;
        if self.n > 56 {
            self.block[self.n..].fill(0);
            self.compress();
            self.n = 0;
        }
        self.block[self.n..56].fill(0);
        self.block[56..].copy_from_slice(&bits.to_be_bytes());
        self.compress();
        let mut out = [0u8; 32];
        for (o, x) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.h) {
            o.copy_from_slice(&x.to_be_bytes());
        }
        self.wipe();
        out
    }

    fn wipe(&mut self) {
        // SAFETY: writes to this value's own fields; volatile so that they
        // are not taken for dead stores of a value about to go.
        unsafe {
            std::ptr::write_volatile(&mut self.h, [0; 8]);
            std::ptr::write_volatile(&mut self.block, [0; 64]);
        }
    }

    fn compress(&mut self) {
        let mut w = [0u32; 64];
        for (i, word) in self.block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = self.h;
        for (k, w) in Self::K.iter().zip(w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(*k)
                .wrapping_add(w);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in self.h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
}

/// HMAC-SHA-256 (RFC 2104) of the concatenation of `parts` under `key`,
/// held to RFC 4231's vectors. Its state is on the stack, zeroed as it is
/// finished: a caller that keys it with a secret scrubs the stack after
/// (`pager::secret::scrub_stack`).
#[cfg(any(feature = "cipher", test))]
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut pad = [0u8; 64];
    for (p, b) in pad.iter_mut().zip(k) {
        *p = b ^ 0x36;
    }
    let mut inner = Sha256::new();
    inner.update(&pad);
    for part in parts {
        inner.update(part);
    }
    let mut inner = inner.finish();
    for (p, b) in pad.iter_mut().zip(k) {
        *p = b ^ 0x5c;
    }
    let mut outer = Sha256::new();
    outer.update(&pad);
    outer.update(&inner);
    // SAFETY: writes to locals; volatile so that they are not taken for
    // dead stores.
    unsafe {
        std::ptr::write_volatile(&mut k, [0; 64]);
        std::ptr::write_volatile(&mut pad, [0; 64]);
        std::ptr::write_volatile(&mut inner, [0; 32]);
    }
    outer.finish()
}

/// HKDF-SHA-256 (RFC 5869): `out` filled with the key `ikm` gives under
/// `salt` for `info`, held to RFC 5869's vectors. At most 255 blocks of
/// output, as the RFC allows.
#[cfg(any(feature = "cipher", test))]
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub(crate) fn hkdf_sha256(salt: &[u8], ikm: &[u8], info: &[u8], out: &mut [u8]) {
    assert!(out.len() <= 255 * 32, "HKDF gives at most 255 blocks");
    let mut prk = hmac_sha256(salt, &[ikm]);
    let mut t = [0u8; 32];
    let mut have = 0usize;
    for (i, chunk) in out.chunks_mut(32).enumerate() {
        let n = [i as u8 + 1];
        t = hmac_sha256(&prk, &[&t[..have], info, &n]);
        have = 32;
        chunk.copy_from_slice(&t[..chunk.len()]);
    }
    // SAFETY: writes to locals, as above.
    unsafe {
        std::ptr::write_volatile(&mut prk, [0; 32]);
        std::ptr::write_volatile(&mut t, [0; 32]);
    }
}

/// How `encrypt` lays an envelope out.
#[derive(Clone, Copy, Debug)]
pub struct EncryptOptions {
    /// Stored bytes a chunk, its ciphertext and its tag together, as a
    /// shift: a chunk holds the plaintext of `Header::chunk_len`, which is
    /// sixteen bytes less. A smaller chunk is less to decrypt for a small
    /// read and more tags.
    pub chunk_shift: u32,
    /// The caller's word for the key in use, stored in the header.
    pub key_id: u64,
}

impl Default for EncryptOptions {
    fn default() -> Self {
        EncryptOptions {
            chunk_shift: DEFAULT_CHUNK_SHIFT,
            key_id: 0,
        }
    }
}

/// Write `src` to `out` as an encrypted object under `aead`, with an id
/// drawn from the operating system, and answer the header written. The
/// object is bound to no context: `encrypt_for` with an empty one.
///
/// `out` receives the envelope from its first byte to its last, in order.
/// Publishing it is the caller's: written under a temporary name and renamed
/// into place, as any object a reader may already hold open is replaced.
#[cfg(unix)]
pub fn encrypt<S, W, A>(
    src: &S,
    out: &mut W,
    aead: &A,
    opts: &EncryptOptions,
) -> crate::Result<Header>
where
    S: Bytes + ?Sized,
    W: Write + ?Sized,
    A: Aead + ?Sized,
{
    encrypt_for(src, out, aead, opts, &[])
}

/// `encrypt`, with the object bound to `context`: the caller's name for
/// which object this is (its path, its URL, a kind and a number), which
/// every chunk's tag covers and the envelope does not store. A reader opens
/// it only by naming the same context (`Encrypted::open_for`,
/// `decrypt_for`), so another object's envelope under the same key, served
/// whole in this one's place, fails its first tag.
#[cfg(unix)]
pub fn encrypt_for<S, W, A>(
    src: &S,
    out: &mut W,
    aead: &A,
    opts: &EncryptOptions,
    context: &[u8],
) -> crate::Result<Header>
where
    S: Bytes + ?Sized,
    W: Write + ?Sized,
    A: Aead + ?Sized,
{
    let mut id = [0u8; 16];
    random(&mut id)?;
    encrypt_with_id(src, out, aead, opts, id, context)
}

/// Random bytes from the kernel's generator without a system call: the
/// vDSO's `getrandom` (Linux 6.11 on), which generates in user space from a
/// state the kernel throws away whenever its generator moves on -- at a
/// fork, and where a virtual machine is copied (vmgenid) -- so that two
/// copies of a process draw apart. For what draws at a rate a system call
/// would show in: a log record's nonce under a cipher (`db::vault`).
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub(crate) mod vdso {
    #[cfg(feature = "cipher")]
    use std::sync::OnceLock;

    #[cfg(feature = "cipher")]
    type Vgetrandom = unsafe extern "C" fn(*mut u8, usize, u32, *mut u8, usize) -> isize;

    /// `struct vgetrandom_opaque_params` (include/uapi/linux/random.h).
    #[cfg(feature = "cipher")]
    #[repr(C)]
    #[derive(Default)]
    struct Params {
        size_of_opaque_state: u32,
        mmap_prot: u32,
        mmap_flags: u32,
        reserved: [u32; 13],
    }

    #[cfg(feature = "cipher")]
    struct Found {
        f: Vgetrandom,
        size: usize,
        prot: i32,
        flags: i32,
    }

    #[cfg(feature = "cipher")]
    #[cfg(target_arch = "x86_64")]
    const NAME: &[u8] = b"__vdso_getrandom";
    #[cfg(feature = "cipher")]
    #[cfg(target_arch = "aarch64")]
    const NAME: &[u8] = b"__kernel_getrandom";

    #[cfg(feature = "cipher")]
    fn found() -> Option<&'static Found> {
        static F: OnceLock<Option<Found>> = OnceLock::new();
        F.get_or_init(find).as_ref()
    }

    /// Whether the vDSO gives `getrandom` here: a test's premise.
    #[cfg(feature = "cipher")]
    #[cfg(test)]
    pub(crate) fn present() -> bool {
        found().is_some()
    }

    #[cfg(feature = "cipher")]
    fn find() -> Option<Found> {
        // SAFETY: a read of the process's auxiliary vector.
        let base = unsafe { libc::getauxval(libc::AT_SYSINFO_EHDR) } as usize;
        if base == 0 {
            return None;
        }
        let at = lookup(base, NAME)?;
        // SAFETY: the vDSO's `getrandom`, found by its name in the image the
        // kernel mapped, and called as the kernel documents it.
        let f: Vgetrandom = unsafe { std::mem::transmute::<usize, Vgetrandom>(at) };
        let mut p = Params::default();
        // SAFETY: the call that answers the state's parameters: no buffer,
        // and a length of all ones with the parameters' place.
        let r = unsafe {
            f(
                std::ptr::null_mut(),
                0,
                0,
                (&mut p as *mut Params).cast(),
                usize::MAX,
            )
        };
        if r != 0 || p.size_of_opaque_state == 0 {
            return None;
        }
        Some(Found {
            f,
            size: p.size_of_opaque_state as usize,
            prot: p.mmap_prot as i32,
            flags: p.mmap_flags as i32,
        })
    }

    /// The address of the vDSO's dynamic symbol `name`, by the image's
    /// section headers, which the kernel maps with it.
    #[cfg(feature = "cipher")]
    fn lookup(base: usize, name: &[u8]) -> Option<usize> {
        // SAFETY: reads within the vDSO's image, whose header says where
        // its tables are; every offset below is the image's own.
        unsafe {
            let at = |off: usize| base + off;
            let u16_at = |off: usize| std::ptr::read_unaligned(at(off) as *const u16);
            let u32_at = |off: usize| std::ptr::read_unaligned(at(off) as *const u32);
            let u64_at = |off: usize| std::ptr::read_unaligned(at(off) as *const u64) as usize;
            if std::slice::from_raw_parts(base as *const u8, 5) != b"\x7fELF\x02" {
                return None;
            }
            let (phoff, shoff) = (u64_at(0x20), u64_at(0x28));
            let (phentsize, phnum) = (u16_at(0x36) as usize, u16_at(0x38) as usize);
            let (shentsize, shnum) = (u16_at(0x3a) as usize, u16_at(0x3c) as usize);
            // The image's first loaded segment says where its addresses
            // begin.
            let bias = (0..phnum)
                .map(|i| phoff + i * phentsize)
                .find(|&ph| u32_at(ph) == 1)
                .map(|ph| base + u64_at(ph + 8) - u64_at(ph + 0x10))?;
            let sh = |i: usize| shoff + i * shentsize;
            let dynsym = (0..shnum).find(|&i| u32_at(sh(i) + 4) == 11)?;
            let (symoff, symsize, entsize) = (
                u64_at(sh(dynsym) + 0x18),
                u64_at(sh(dynsym) + 0x20),
                u64_at(sh(dynsym) + 0x38),
            );
            let strtab = u32_at(sh(dynsym) + 0x28) as usize;
            if entsize == 0 || strtab >= shnum {
                return None;
            }
            let stroff = u64_at(sh(strtab) + 0x18);
            for s in (0..symsize / entsize).map(|i| symoff + i * entsize) {
                let value = u64_at(s + 8);
                if value == 0 {
                    continue;
                }
                let n = std::ffi::CStr::from_ptr(
                    at(stroff + u32_at(s) as usize) as *const libc::c_char
                );
                if n.to_bytes() == name {
                    return Some(bias + value);
                }
            }
            None
        }
    }

    /// A state of the vDSO's generator, one thread's at a time.
    #[cfg(feature = "cipher")]
    pub(crate) struct State {
        at: *mut u8,
        len: usize,
    }

    // SAFETY: the state is a mapping this owns, used through `&mut`.
    #[cfg(feature = "cipher")]
    unsafe impl Send for State {}

    #[cfg(feature = "cipher")]
    impl State {
        /// A state of the generator's, where the vDSO has one.
        #[cfg(feature = "cipher")]
        pub(crate) fn new() -> Option<State> {
            let f = found()?;
            let page = crate::bytes::os_page_size().max(4096);
            let len = f.size.div_ceil(page) * page;
            // SAFETY: a new anonymous mapping as the vDSO asks for its
            // state, at an address the kernel chooses.
            let p = unsafe { libc::mmap(std::ptr::null_mut(), len, f.prot, f.flags, -1, 0) };
            if p == libc::MAP_FAILED {
                return None;
            }
            Some(State { at: p.cast(), len })
        }

        /// `buf` filled; false where the generator would not.
        #[cfg(feature = "cipher")]
        pub(crate) fn fill(&mut self, buf: &mut [u8]) -> bool {
            let Some(f) = found() else { return false };
            // SAFETY: the vDSO's call over a buffer this borrows and the
            // state this owns, of the size the vDSO asked for.
            let r = unsafe { (f.f)(buf.as_mut_ptr(), buf.len(), 0, self.at, f.size) };
            r == buf.len() as isize
        }
    }

    #[cfg(feature = "cipher")]
    impl Drop for State {
        fn drop(&mut self) {
            // SAFETY: the mapping `new` made, used by nothing after.
            unsafe { libc::munmap(self.at.cast(), self.len) };
        }
    }
}

/// Bytes from the operating system's generator: `getrandom` on Linux, which
/// waits until the pool is seeded, and `/dev/urandom` elsewhere. The one
/// source of every id, key and nonce prefix the crate draws.
#[cfg(unix)]
pub(crate) fn random(buf: &mut [u8]) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut at = 0;
        while at < buf.len() {
            // SAFETY: the pointer and length are of the slice's unfilled
            // part.
            let n = unsafe { libc::getrandom(buf[at..].as_mut_ptr().cast(), buf.len() - at, 0) };
            if n < 0 {
                let e = Error::last_os_error();
                if e.kind() == ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            at += n as usize;
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")?.read_exact(buf)
    }
}

/// `encrypt_for` with the id given: for a target with no random source of
/// its own, and for a test that needs the same bytes twice.
///
/// An id must never be used for two objects under one key. Each chunk's
/// nonce is drawn from the whole id, the first eight bytes of its SHA-256,
/// then the chunk's index, so two distinct ids share a nonce only where
/// those eight bytes collide, whatever the ids' shape where nobody chose
/// them to collide (the module's docs): at random, a chance
/// of two to the minus thirty-two over some ninety thousand objects under
/// one key.
pub fn encrypt_with_id<S, W, A>(
    src: &S,
    out: &mut W,
    aead: &A,
    opts: &EncryptOptions,
    id: [u8; 16],
    context: &[u8],
) -> crate::Result<Header>
where
    S: Bytes + ?Sized,
    W: Write + ?Sized,
    A: Aead + ?Sized,
{
    let hdr = Header::new(src.len(), opts.chunk_shift, id, opts.key_id)?;
    let aad = hdr.aad(context);
    // Written a megabyte at a time, each piece at a megabyte's offset in a
    // file written from its start: the page cache sizes its folios by the
    // write that makes them, and the envelope is read far more than it is
    // written.
    let mut buf = Vec::with_capacity(WRITE_PIECE + hdr.stored_chunk());
    buf.extend_from_slice(&hdr.encode());
    buf.resize(DATA_START as usize, 0);
    for c in 0..hdr.chunks() {
        let (at, n) = (buf.len(), hdr.chunk_plain_len(c));
        buf.resize(at + n, 0);
        src.read_at(hdr.plain_off(c), &mut buf[at..])?;
        let tag = aead.encrypt(&hdr.nonce(c), &aad, &mut buf[at..]);
        buf.extend_from_slice(&tag);
        let whole = buf.len() / WRITE_PIECE * WRITE_PIECE;
        for piece in buf[..whole].chunks(WRITE_PIECE) {
            out.write_all(piece)?;
        }
        buf.drain(..whole);
    }
    out.write_all(&buf)?;
    Ok(hdr)
}

/// The header of the object `src` holds, after everything an open checks
/// before a tag: long enough to be one, a header that parses, zeroes from
/// the header to the first chunk, which no tag covers and a reader
/// therefore looks at, and the length the header describes.
pub(crate) fn checked_header<B: Bytes + ?Sized>(src: &B) -> Result<Header> {
    // The header's page in one read.
    let mut head = [0u8; DATA_START as usize];
    if src.len() < DATA_START {
        return Err(refused("too short to be an encrypted object"));
    }
    src.read_at(0, &mut head)?;
    let hdr = Header::parse(&head)?;
    if head[Header::LEN..].iter().any(|&b| b != 0) {
        return Err(refused(
            "an encrypted object with something other than zeroes after its header",
        ));
    }
    if src.len() != hdr.stored_len() {
        return Err(refused(&format!(
            "an encrypted object of {} bytes whose header describes {}: cut short, or grown",
            src.len(),
            hdr.stored_len()
        )));
    }
    Ok(hdr)
}

/// A header read in an envelope of a store's own, whose format the manifest
/// has said and the open has taken: another version there is a changed byte,
/// and no later release's file.
#[cfg(feature = "cipher")]
pub(crate) fn of_a_store<T>(r: Result<T>) -> Result<T> {
    r.map_err(|e| match e.kind() {
        ErrorKind::Unsupported => refused(&format!("a changed byte in a header: {e}")),
        _ => e,
    })
}

/// What a chunk that fails its tag is refused with.
fn chunk_refused(c: u64) -> Error {
    refused(&format!(
        "chunk {c} of an encrypted object failed its check: the key is wrong, the object was \
         changed, or it is another object than the one named"
    ))
}

/// Write the plaintext of the object `src` holds to `out`, from its first
/// byte to its last, and answer the header read: `encrypt` undone, for a
/// caller that wants the whole object and not a reader over it.
///
/// Every check an `Encrypted` makes is made: the header's at the start, and
/// each chunk's tag before a byte of that chunk is written. A chunk that
/// fails ends the call with some of the chunks before it already in `out`
/// and nothing of it or after it, so a caller that cannot use a prefix
/// writes to a place it discards on an error.
///
/// The object is named by no context: `decrypt_for` with an empty one.
pub fn decrypt<S, W, A>(src: &S, out: &mut W, aead: &A) -> crate::Result<Header>
where
    S: Bytes + ?Sized,
    W: Write + ?Sized,
    A: Aead + ?Sized,
{
    decrypt_for(src, out, aead, &[])
}

/// `decrypt` of the object the writer bound to `context`
/// (`encrypt_for`): another object's envelope fails its first tag.
pub fn decrypt_for<S, W, A>(src: &S, out: &mut W, aead: &A, context: &[u8]) -> crate::Result<Header>
where
    S: Bytes + ?Sized,
    W: Write + ?Sized,
    A: Aead + ?Sized,
{
    let hdr = checked_header(src)?;
    let aad = hdr.aad(context);
    // Plaintext, given back zeroed whatever the call's end.
    let mut wiped = Wiped(Vec::with_capacity(WRITE_PIECE + hdr.stored_chunk()));
    let buf = &mut wiped.0;
    let mut stored = Vec::new();
    for c in 0..hdr.chunks() {
        let (at, n) = (buf.len(), hdr.chunk_plain_len(c));
        let mut tag = [0u8; TAG];
        match src.slice_at(hdr.stored_off(c), n + TAG) {
            Some(s) => {
                buf.extend_from_slice(&s[..n]);
                tag.copy_from_slice(&s[n..]);
            }
            None => {
                stored.resize(n + TAG, 0);
                src.read_at(hdr.stored_off(c), &mut stored)?;
                buf.extend_from_slice(&stored[..n]);
                tag.copy_from_slice(&stored[n..]);
            }
        }
        if !aead.decrypt(&hdr.nonce(c), &aad, &mut buf[at..], &tag) {
            return Err(crate::Error::from(chunk_refused(c)));
        }
        if buf.len() >= WRITE_PIECE {
            out.write_all(buf)?;
            buf.clear();
        }
    }
    out.write_all(buf)?;
    Ok(hdr)
}

/// Bytes that held a key or plaintext, zeroed to the whole of their
/// allocation where they are dropped.
pub(crate) struct Wiped(pub(crate) Vec<u8>);

impl Drop for Wiped {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// `v`'s allocation zeroed, to its capacity.
fn wipe(v: &mut Vec<u8>) {
    let (p, cap) = (v.as_mut_ptr(), v.capacity());
    for i in 0..cap {
        // SAFETY: inside the allocation, which a write may touch whether
        // or not the vector's length covers it; volatile so that it is not
        // taken for a store the free makes dead.
        unsafe { std::ptr::write_volatile(p.add(i), 0) };
    }
}

/// The thread's buffers for the chunks a reader does not keep: a chunk's
/// stored bytes, read whole from a source that cannot lend them, and the
/// last few chunks decrypted, each with whose it is. The thread's rather
/// than the reader's, since a reader is shared between threads, and `Cell`s
/// so that a reader over a reader finds an empty buffer rather than a
/// borrow in use.
struct Scratch {
    stored: Cell<Vec<u8>>,
    memo: Cell<Vec<Remembered>>,
}

/// A decrypted chunk the thread remembers: which reader's, which chunk,
/// and its plaintext. No reader's while it is being filled or was refused.
#[derive(Default)]
struct Remembered {
    of: Option<(u64, u64)>,
    plain: Vec<u8>,
}

/// The most chunks a thread remembers, and the most plaintext they may come
/// to: a chunk larger than the second is remembered alone.
///
/// One was not enough. A value in a block is read as the piece of the block
/// it lies in, and that piece lies across two chunks more often than in
/// one, so a walk of a block's values asked for the same two chunks turn
/// about and decrypted both at every value: a scan through a reader that
/// keeps nothing ran at a twenty-sixth of the rate of one that keeps
/// (`supdb-segmentblocks-enc` against `-encbounded` in the suite). A chunk
/// takes the place its index names among these, so a walk's two chunks have
/// a place each and the chunks behind it are put out as it moves on.
const REMEMBERED: usize = 8;
const REMEMBERED_BYTES: usize = 64 << 10;

thread_local! {
    static SCRATCH: Scratch = const {
        Scratch {
            stored: Cell::new(Vec::new()),
            memo: Cell::new(Vec::new()),
        }
    };
}

// For the tests: the kept plaintexts this thread has begun to make.
#[cfg(all(test, not(target_family = "wasm")))]
thread_local! {
    static KEPT_MADE: Cell<u64> = const { Cell::new(0) };
}

// For the tests: the page a bound counts by, the system's unless a test
// says another.
#[cfg(all(test, not(target_family = "wasm")))]
thread_local! {
    static COUNTED_PAGE: Cell<usize> = Cell::new(crate::bytes::os_page_size());
}

/// Reader ids, one per open.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// How a reader holds what it decrypts.
#[derive(Clone, Copy, Debug)]
pub struct ReadOptions {
    /// The most plaintext the reader keeps, in bytes. A chunk is decrypted
    /// at the first read that touches it and kept, until this much is held;
    /// a kept chunk is lent as a mapping lends, and never decrypted again.
    /// Past the bound, and at zero, a read decrypts what it touches each
    /// time and the reader's memory does not grow.
    ///
    /// What is held is counted by the pages it takes and not by its bytes:
    /// a page counts whole from the first chunk that writes to it, so that
    /// chunks kept apart, of which each may lie on two pages, hold no more
    /// memory than this. A bound below a page keeps nothing of an object
    /// that is longer. A range that does not fit whole in the room left is
    /// read and none of it kept, so that one long read does not spend the
    /// room on its first part.
    ///
    /// Without a bound, the default, a reader comes to hold as much
    /// plaintext as its reads have touched, up to the whole object, until
    /// it is dropped. Nothing is kept on a wasm target, whatever this says.
    ///
    /// A reader that keeps asks the kernel for the fresh pages of a long
    /// range in one call (`MADV_POPULATE_WRITE`, Linux) before its chunks
    /// are decrypted into them, where each chunk's first write would
    /// otherwise fault its page in alone. Only a range of several chunks is
    /// asked for, and only one the reader has room to keep, so a read of
    /// one chunk and a reader at its bound take no page they will not
    /// write.
    pub keep_bytes: u64,
}

impl Default for ReadOptions {
    fn default() -> Self {
        ReadOptions {
            keep_bytes: u64::MAX,
        }
    }
}

/// A chunk's place in the kept plaintext: nothing there, one thread filling
/// it, or filled for good.
#[cfg(not(target_family = "wasm"))]
const EMPTY: u8 = 0;
#[cfg(not(target_family = "wasm"))]
const BUSY: u8 = 1;
#[cfg(not(target_family = "wasm"))]
const READY: u8 = 2;

/// How many ranges of kept chunks a reader remembers whole, and the fewest
/// chunks worth remembering: a shorter range is as cheap to walk.
#[cfg(not(target_family = "wasm"))]
const KNOWN: usize = 4;
#[cfg(not(target_family = "wasm"))]
const KNOWN_MIN: u64 = 8;
#[cfg(not(target_family = "wasm"))]
const UNKNOWN: u64 = u64::MAX;

/// The plaintext a reader keeps: an anonymous mapping the object's length,
/// which costs nothing until a chunk is written into it, and each chunk's
/// state.
///
/// A chunk is written once, by the one thread that moved it from `EMPTY` to
/// `BUSY`, and is `READY` only after; nothing is lent or copied out of a
/// chunk that is not `READY`, and a `READY` chunk is never written again.
/// That is the whole of what makes lending from it sound.
#[cfg(not(target_family = "wasm"))]
struct Kept {
    map: memmap2::MmapRaw,
    state: Box<[std::sync::atomic::AtomicU8]>,
    /// Plaintext bytes held.
    bytes: AtomicU64,
    /// What bounds them; `None` for a reader without a bound, which counts
    /// no page.
    bound: Option<Bound>,
    /// Chunks `READY`, and whether that is all of them.
    ready: AtomicU64,
    whole: std::sync::atomic::AtomicBool,
    /// Ranges of chunks known `READY`, first and last packed in a word: a
    /// section a `Blob` borrows is asked for again at every lookup, and a
    /// walk of its chunks' states each time would cost what the borrow
    /// saves.
    known: [AtomicU64; KNOWN],
    /// For the tests: chunk states looked at by a borrow, chunks claimed for
    /// a fill, the bytes of pages asked for ahead, and the look at the bound
    /// before a claim switched off.
    #[cfg(test)]
    walked: AtomicU64,
    #[cfg(test)]
    claims: AtomicU64,
    #[cfg(all(test, target_os = "linux"))]
    asked: AtomicU64,
    #[cfg(test)]
    no_look: std::sync::atomic::AtomicBool,
    /// The turns of a wait that left the core.
    #[cfg(test)]
    naps: AtomicU64,
}

/// The memory a bounded reader's kept chunks take, by the page.
#[cfg(not(target_family = "wasm"))]
struct Bound {
    /// The most it may come to, and what it comes to.
    limit: u64,
    held: AtomicU64,
    /// The object's length, and the bytes of a page.
    len: u64,
    page: u64,
    /// How many of the chunks kept or being filled lie on each page. A
    /// chunk is 496 bytes or more, so a page of 64 KiB holds 134 at most.
    chunks: Box<[std::sync::atomic::AtomicU8]>,
    /// Held to change the counts, so that a page is counted once and the
    /// limit is met by no two claims together. A look takes no lock.
    turn: std::sync::Mutex<()>,
}

#[cfg(not(target_family = "wasm"))]
impl Bound {
    fn new(limit: u64, len: u64) -> Bound {
        #[cfg(test)]
        let page = COUNTED_PAGE.with(|p| p.get()) as u64;
        #[cfg(not(test))]
        let page = crate::bytes::os_page_size() as u64;
        Bound {
            limit,
            held: AtomicU64::new(0),
            len,
            page,
            chunks: (0..len.div_ceil(page))
                .map(|_| std::sync::atomic::AtomicU8::new(0))
                .collect(),
            turn: std::sync::Mutex::new(()),
        }
    }

    /// The pages plaintext `from..to` lies on: each one's bytes inside the
    /// object, and its count.
    fn pages(
        &self,
        from: u64,
        to: u64,
    ) -> impl Iterator<Item = (u64, &std::sync::atomic::AtomicU8)> {
        let (a, b) = (from / self.page, to.div_ceil(self.page));
        (a..b).map(|p| {
            let bytes = self.page.min(self.len - p * self.page);
            (bytes, &self.chunks[p as usize])
        })
    }

    /// Whether there is room for the pages of `from..to` that hold nothing
    /// yet.
    fn fits(&self, from: u64, to: u64) -> bool {
        let room = self.limit.saturating_sub(self.held.load(Ordering::Relaxed));
        let mut need = 0;
        self.pages(from, to).all(|(bytes, chunks)| {
            if chunks.load(Ordering::Relaxed) == 0 {
                need += bytes;
            }
            need <= room
        })
    }

    /// Room for the chunk at `from..to`, taken; false where there is none.
    fn take(&self, from: u64, to: u64) -> bool {
        let _turn = self.turn.lock().unwrap_or_else(|e| e.into_inner());
        if !self.fits(from, to) {
            return false;
        }
        debug_assert!(self.turn.try_lock().is_err(), "counted out of turn");
        for (bytes, chunks) in self.pages(from, to) {
            if chunks.fetch_add(1, Ordering::Relaxed) == 0 {
                self.held.fetch_add(bytes, Ordering::Relaxed);
            }
        }
        true
    }

    /// What `take` of the same chunk took, given back.
    fn give(&self, from: u64, to: u64) {
        let _turn = self.turn.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(self.turn.try_lock().is_err(), "counted out of turn");
        for (bytes, chunks) in self.pages(from, to) {
            if chunks.fetch_sub(1, Ordering::Relaxed) == 1 {
                self.held.fetch_sub(bytes, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl Kept {
    /// A turn of the wait for a chunk another thread fills, the `turn`th. A
    /// fill of a source at hand takes about as long as the first turns, which
    /// keep the core; one that reads a slow source takes as long as that
    /// does, and the turns past them leave the core to others.
    #[cold]
    #[inline(never)]
    fn wait(&self, turn: u32) {
        if turn < 256 {
            return std::hint::spin_loop();
        }
        #[cfg(test)]
        self.naps.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_micros(100));
    }

    fn new(hdr: &Header, opts: &ReadOptions) -> Option<Kept> {
        #[cfg(test)]
        KEPT_MADE.with(|m| m.set(m.get() + 1));
        let (limit, len) = (opts.keep_bytes, usize::try_from(hdr.plain_len).ok()?);
        if limit == 0 || len == 0 {
            return None;
        }
        // A mapping the kernel will not make, an object past what it will
        // promise, is a reader that keeps nothing and not one that fails.
        let map: memmap2::MmapRaw = memmap2::MmapOptions::new().len(len).map_anon().ok()?.into();
        // No page larger than the system's: where the kernel gives
        // anonymous memory in larger ones, a chunk of four kilobytes could
        // hold two megabytes, and the bound would count neither. And
        // plaintext, which a core file is not to hold. Asked, and not
        // checked, as for the pager's views.
        #[cfg(target_os = "linux")]
        // SAFETY: advice over the whole of the mapping just made.
        unsafe {
            libc::madvise(map.as_mut_ptr().cast(), len, libc::MADV_NOHUGEPAGE);
            libc::madvise(map.as_mut_ptr().cast(), len, libc::MADV_DONTDUMP);
        }
        Some(Kept {
            map,
            state: (0..hdr.chunks())
                .map(|_| std::sync::atomic::AtomicU8::new(EMPTY))
                .collect(),
            bytes: AtomicU64::new(0),
            bound: (limit != u64::MAX).then(|| Bound::new(limit, hdr.plain_len)),
            ready: AtomicU64::new(0),
            whole: std::sync::atomic::AtomicBool::new(false),
            known: std::array::from_fn(|_| AtomicU64::new(UNKNOWN)),
            #[cfg(test)]
            walked: AtomicU64::new(0),
            #[cfg(test)]
            claims: AtomicU64::new(0),
            #[cfg(all(test, target_os = "linux"))]
            asked: AtomicU64::new(0),
            #[cfg(test)]
            no_look: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            naps: AtomicU64::new(0),
        })
    }

    /// Whether there is room to keep every chunk of plaintext `from..to`,
    /// which begins and ends where chunks do.
    fn fits(&self, from: u64, to: u64) -> bool {
        self.bound.as_ref().is_none_or(|b| b.fits(from, to))
    }

    /// Whether every chunk from `first` to `last` is known kept, without a
    /// look at any of them.
    fn knows(&self, first: u64, last: u64) -> bool {
        // An empty place reads as the one chunk at the top of what an index
        // counts, which no range asked about here lies in.
        self.known.iter().any(|k| {
            let k = k.load(Ordering::Acquire);
            k >> 32 <= first && last <= k & 0xffff_ffff
        })
    }

    /// Remember that every chunk from `first` to `last` is kept, in place of
    /// the shortest range remembered if this one is longer: the long ranges
    /// are the sections, and a run of values must not put one out.
    fn note(&self, first: u64, last: u64) {
        let chunks = last - first + 1;
        if last >= u64::from(u32::MAX) {
            return;
        }
        let span = |k: u64| match k {
            UNKNOWN => 0,
            k => (k & 0xffff_ffff) - (k >> 32) + 1,
        };
        let shortest = self
            .known
            .iter()
            .min_by_key(|k| span(k.load(Ordering::Relaxed)))
            .expect("a range to replace");
        if span(shortest.load(Ordering::Relaxed)) < chunks {
            shortest.store(first << 32 | last, Ordering::Release);
        }
    }

    /// The pages under plaintext `from..to` made present in one call, so
    /// that the chunks about to be decrypted into them fault on none.
    fn populate(&self, from: u64, to: u64) {
        #[cfg(target_os = "linux")]
        if from < to {
            let page = crate::bytes::os_page_size();
            let (a, b) = (from as usize / page * page, to as usize);
            #[cfg(all(test, target_os = "linux"))]
            self.asked.fetch_add((b - a) as u64, Ordering::Relaxed);
            // SAFETY: a range inside this mapping, which lives as long as
            // `self`. The advice faults the pages in as a write would and
            // writes nothing: a chunk already kept reads the same after.
            unsafe {
                libc::madvise(
                    self.map.as_mut_ptr().add(a).cast(),
                    b - a,
                    libc::MADV_POPULATE_WRITE,
                );
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (from, to);
    }

    /// `len` kept bytes at `off`.
    ///
    /// # Safety
    ///
    /// Every chunk the range lies in is `READY`, as an `Acquire` load of
    /// its state or of a range in `known` said.
    unsafe fn lend(&self, off: u64, len: usize) -> &[u8] {
        // SAFETY: the range is inside the mapping, which lives as long as
        // `self`; its chunks are `READY`, so nothing writes them again.
        unsafe { std::slice::from_raw_parts(self.map.as_ptr().add(off as usize), len) }
    }
}

/// A chunk being filled: back to `EMPTY`, with what it took of the bound
/// given back, unless the fill ends well. A cipher that panics must not leave a
/// chunk every other thread waits on.
#[cfg(not(target_family = "wasm"))]
struct Filling<'a> {
    kept: &'a Kept,
    chunk: usize,
    /// The chunk's plaintext, once there is room for it.
    took: Option<(u64, u64)>,
}

#[cfg(not(target_family = "wasm"))]
impl Drop for Filling<'_> {
    fn drop(&mut self) {
        if let Some((from, to)) = self.took {
            self.kept.bytes.fetch_sub(to - from, Ordering::Relaxed);
            if let Some(b) = &self.kept.bound {
                b.give(from, to);
            }
        }
        self.kept.state[self.chunk].store(EMPTY, Ordering::Release);
    }
}

/// Division by a chunk's plaintext length, which the tag leaves short of a
/// power of two, as a multiply and a shift: a read finds its chunk at every
/// call, and a divide there is a tenth of a lookup.
///
/// For a divisor `d` of at most `2^l` and any `n` below `2^56`, with
/// `k = 56 + l` and `m = floor(2^k / d) + 1`, `floor(n * m / 2^k)` is
/// `floor(n / d)`: `m * d` overshoots `2^k` by at most `d`, so the product
/// overshoots `n / d` by at most `n / 2^k`, which is under `1 / d` since
/// `n * d < 2^k`, and that much cannot carry a quotient to the next whole
/// number. A header's chunk count and chunk length keep every offset under
/// `2^56`.
#[derive(Clone, Copy)]
pub(crate) struct Per {
    d: u64,
    m: u64,
    k: u32,
}

impl Per {
    pub(crate) fn new(d: u64) -> Per {
        let k = 56 + (64 - (d - 1).leading_zeros());
        Per {
            d,
            m: ((1u128 << k) / u128::from(d)) as u64 + 1,
            k,
        }
    }

    /// `n / d` and `n % d`, for `n` below `2^56`.
    #[inline]
    pub(crate) fn of(&self, n: u64) -> (u64, usize) {
        let q = ((u128::from(n) * u128::from(self.m)) >> self.k) as u64;
        (q, (n - q * self.d) as usize)
    }
}

/// An encrypted object read as its plaintext: a `Bytes` over the stored
/// object `src`, under the key `aead` holds.
pub struct Encrypted<B: Bytes, A: Aead> {
    src: B,
    aead: A,
    hdr: Header,
    aad: Box<[u8]>,
    per: Per,
    id: u64,
    #[cfg(not(target_family = "wasm"))]
    kept: Option<Kept>,
}

impl<B: Bytes, A: Aead> Encrypted<B, A> {
    /// Open the object `src` holds, keeping every chunk it decrypts
    /// (`ReadOptions::default`).
    pub fn open(src: B, aead: A) -> crate::Result<Encrypted<B, A>> {
        Encrypted::open_with(src, aead, &ReadOptions::default())
    }

    /// Open the object `src` holds. Reads the header and the first chunk
    /// (`Header::open_probe` bytes) and verifies that chunk, so a wrong key,
    /// a changed header and a length that is not the header's are refused
    /// here and not at some later read. The object is named by no context:
    /// `open_for` with an empty one.
    pub fn open_with(src: B, aead: A, opts: &ReadOptions) -> crate::Result<Encrypted<B, A>> {
        Encrypted::open_for(src, aead, &[], opts)
    }

    /// Open the object the writer bound to `context` (`encrypt_for`): the
    /// caller's name for which object it expects, held to every chunk's
    /// tag, so that another object's envelope under the same key is
    /// refused here, at the first chunk.
    pub fn open_for(
        src: B,
        aead: A,
        context: &[u8],
        opts: &ReadOptions,
    ) -> crate::Result<Encrypted<B, A>> {
        let hdr = checked_header(&src)?;
        #[cfg(target_family = "wasm")]
        let _ = opts;
        #[allow(unused_mut)]
        let mut e = Encrypted {
            aad: hdr.aad(context).into_boxed_slice(),
            per: Per::new(hdr.chunk_len() as u64),
            #[cfg(not(target_family = "wasm"))]
            kept: None,
            src,
            aead,
            hdr,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        };
        // The first chunk's tag before anything is sized by the header's
        // length: the kept plaintext is a mapping that length and a byte a
        // chunk, and the length was checked only against the source's,
        // which for a remote object is the server's word. A reader that
        // keeps takes the chunk verified into its place, decrypted once.
        #[cfg(not(target_family = "wasm"))]
        if opts.keep_bytes > 0 {
            let mut first = Wiped(vec![0u8; hdr.chunk_plain_len(0)]);
            e.open_chunk(0, &mut first.0)?;
            e.kept = Kept::new(&hdr, opts);
            e.keep_with(0, |dst| {
                dst.copy_from_slice(&first.0);
                Ok(())
            })?;
            return Ok(e);
        }
        e.with_chunk(0, |_| ())?;
        Ok(e)
    }

    /// The envelope's header, as its tag was checked.
    pub fn header(&self) -> &Header {
        &self.hdr
    }

    /// The stored object this reads through.
    pub fn source(&self) -> &B {
        &self.src
    }

    /// The plaintext the reader holds now, in bytes.
    pub fn kept_bytes(&self) -> u64 {
        #[cfg(not(target_family = "wasm"))]
        if let Some(k) = &self.kept {
            return k.bytes.load(Ordering::Relaxed);
        }
        0
    }

    /// Read chunk `c` from the source into `dst`, which is the chunk's
    /// length, and decrypt it there: the chunk's plaintext, or zeroes and an
    /// error.
    fn open_chunk(&self, c: u64, dst: &mut [u8]) -> Result<()> {
        let (n, at) = (dst.len(), self.hdr.stored_off(c));
        let mut tag = [0u8; TAG];
        let mut take = |stored: &[u8]| {
            dst.copy_from_slice(&stored[..n]);
            tag.copy_from_slice(&stored[n..]);
        };
        match self.src.slice_at(at, n + TAG) {
            Some(stored) => take(stored),
            // One read for the chunk and its tag, and a copy: a source that
            // cannot lend is one whose reads are the cost.
            None => {
                let mut buf = SCRATCH.try_with(|s| s.stored.take()).unwrap_or_default();
                buf.clear();
                buf.resize(n + TAG, 0);
                let r = self.src.read_at(at, &mut buf).map(|()| take(&buf));
                let _ = SCRATCH.try_with(|s| s.stored.set(buf));
                r?
            }
        }
        if !self.aead.decrypt(&self.hdr.nonce(c), &self.aad, dst, &tag) {
            // Whatever the cipher left there is not plaintext anyone may see.
            dst.fill(0);
            return Err(chunk_refused(c));
        }
        Ok(())
    }

    /// Chunk `c`'s plaintext for a reader that does not keep it: decrypted
    /// into the place the thread remembers it in, unless it is there
    /// already. A read made as the thread's locals are destroyed, by another
    /// local's drop, may find this one gone: its chunk is remembered nowhere,
    /// and zeroed after.
    fn with_chunk<R>(&self, c: u64, f: impl FnOnce(&[u8]) -> R) -> Result<R> {
        let mut memo = SCRATCH.try_with(|s| s.memo.take()).unwrap_or_default();
        if memo.len() < REMEMBERED {
            memo.resize_with(REMEMBERED, Remembered::default);
        }
        let places = (REMEMBERED_BYTES / self.hdr.chunk_len()).clamp(1, REMEMBERED);
        let slot = &mut memo[(c % places as u64) as usize];
        // Nobody's while it is being filled: an error below leaves it so.
        let held = slot.of.take() == Some((self.id, c));
        let r = if held {
            Ok(())
        } else {
            slot.plain.clear();
            slot.plain.resize(self.hdr.chunk_plain_len(c), 0);
            self.open_chunk(c, &mut slot.plain)
                .inspect_err(|_| slot.plain.clear())
        };
        let r = r.map(|()| {
            slot.of = Some((self.id, c));
            f(&slot.plain)
        });
        let mut memo = Some(memo);
        let _ = SCRATCH.try_with(|s| s.memo.set(memo.take().unwrap_or_default()));
        for m in memo.iter_mut().flatten() {
            wipe(&mut m.plain);
        }
        r
    }

    /// Whether chunk `c` is kept, decrypting it into its place if the reader
    /// keeps chunks, has room for this one and nobody has yet. `false` is a
    /// chunk the caller reads the other way.
    #[cfg(not(target_family = "wasm"))]
    fn keep(&self, c: u64) -> Result<bool> {
        self.keep_with(c, |dst| self.open_chunk(c, dst))
    }

    /// `keep`, with the chunk's place filled by `fill`: its decryption, or
    /// at the open a copy of the first chunk the open verified.
    #[cfg(not(target_family = "wasm"))]
    fn keep_with(&self, c: u64, fill: impl FnOnce(&mut [u8]) -> Result<()>) -> Result<bool> {
        let Some(k) = &self.kept else {
            return Ok(false);
        };
        let state = &k.state[c as usize];
        let n = self.hdr.chunk_plain_len(c);
        let from = self.hdr.plain_off(c);
        let to = from + n as u64;
        let mut looks_at = 0u32;
        loop {
            match state.load(Ordering::Acquire) {
                READY => return Ok(true),
                EMPTY => {
                    // A look before the claim, so that a reader at its bound
                    // does not take and give back every chunk it reads.
                    #[cfg(test)]
                    let looks = !k.no_look.load(Ordering::Relaxed);
                    #[cfg(not(test))]
                    let looks = true;
                    if looks && !k.fits(from, to) {
                        return Ok(false);
                    }
                    if state
                        .compare_exchange(EMPTY, BUSY, Ordering::Acquire, Ordering::Relaxed)
                        .is_err()
                    {
                        continue;
                    }
                    #[cfg(test)]
                    k.claims.fetch_add(1, Ordering::Relaxed);
                    let mut filling = Filling {
                        kept: k,
                        chunk: c as usize,
                        took: None,
                    };
                    if k.bound.as_ref().is_some_and(|b| !b.take(from, to)) {
                        return Ok(false);
                    }
                    k.bytes.fetch_add(n as u64, Ordering::Relaxed);
                    filling.took = Some((from, to));
                    // SAFETY: this thread moved the chunk from `EMPTY` to
                    // `BUSY`, so no other writes it and none reads it until
                    // it is `READY`; its bytes are inside the mapping.
                    let dst = unsafe {
                        std::slice::from_raw_parts_mut(k.map.as_mut_ptr().add(from as usize), n)
                    };
                    fill(dst)?;
                    std::mem::forget(filling);
                    state.store(READY, Ordering::Release);
                    // `AcqRel`: each count takes the one before it, so whoever
                    // reads `whole` has every fill behind it.
                    if k.ready.fetch_add(1, Ordering::AcqRel) + 1 == k.state.len() as u64 {
                        k.whole.store(true, Ordering::Release);
                    }
                    return Ok(true);
                }
                // Another thread is filling it, and its `Filling` ends the
                // wait however the fill ends: with the chunk, or with its
                // place given back for this thread to fill.
                _ => {
                    k.wait(looks_at);
                    looks_at = looks_at.saturating_add(1);
                }
            }
        }
    }

    /// Whether the chunks from `first` to `last` are to be kept as they are
    /// read: one, which `keep` holds to the bound, or a range there is room
    /// for whole.
    #[cfg(not(target_family = "wasm"))]
    fn keeps(&self, first: u64, last: u64) -> bool {
        first == last
            || self.kept.as_ref().is_none_or(|k| {
                let to = self.hdr.plain_off(last) + self.hdr.chunk_plain_len(last) as u64;
                k.fits(self.hdr.plain_off(first), to)
            })
    }

    /// Whether chunk `c` is kept already.
    #[cfg(not(target_family = "wasm"))]
    fn is_kept(&self, c: u64) -> Result<bool> {
        let kept = self.kept.as_ref();
        Ok(kept.is_some_and(|k| k.state[c as usize].load(Ordering::Acquire) == READY))
    }

    #[cfg(target_family = "wasm")]
    fn keep(&self, _c: u64) -> Result<bool> {
        Ok(false)
    }

    #[cfg(target_family = "wasm")]
    fn keeps(&self, _first: u64, _last: u64) -> bool {
        false
    }

    #[cfg(target_family = "wasm")]
    fn is_kept(&self, _c: u64) -> Result<bool> {
        Ok(false)
    }
}

/// What this thread remembers of the reader's plaintext (`with_chunk`) is
/// zeroed and forgotten where the reader drops. Another thread's is
/// written over as that thread decrypts, and zeroed only then.
impl<B: Bytes, A: Aead> Drop for Encrypted<B, A> {
    fn drop(&mut self) {
        let id = self.id;
        let _ = SCRATCH.try_with(|s| {
            let mut memo = s.memo.take();
            for m in memo
                .iter_mut()
                .filter(|m| m.of.is_some_and(|(of, _)| of == id))
            {
                m.of = None;
                wipe(&mut m.plain);
                m.plain.clear();
            }
            s.memo.set(memo);
        });
    }
}

impl<B: Bytes, A: Aead> Bytes for Encrypted<B, A> {
    fn len(&self) -> u64 {
        self.hdr.plain_len
    }

    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()> {
        let end = off
            .checked_add(dst.len() as u64)
            .filter(|&e| e <= self.hdr.plain_len)
            .ok_or_else(|| short(off, dst.len(), self.hdr.plain_len))?;
        let (mut at, mut done) = (off, 0usize);
        let keeps = end <= at || self.keeps(self.per.of(at).0, self.per.of(end - 1).0);
        while at < end {
            let (c, lo) = self.per.of(at);
            let whole = self.hdr.chunk_plain_len(c);
            let n = (whole - lo).min(dst.len() - done);
            let part = &mut dst[done..done + n];
            let r = match if keeps { self.keep(c) } else { self.is_kept(c) } {
                #[cfg(not(target_family = "wasm"))]
                Ok(true) => {
                    let k = self.kept.as_ref().expect("a kept chunk");
                    // SAFETY: `keep` answered that the chunk is `READY`.
                    part.copy_from_slice(unsafe { k.lend(at, n) });
                    Ok(())
                }
                #[cfg(target_family = "wasm")]
                Ok(true) => unreachable!("nothing is kept here"),
                // A whole chunk goes straight into the caller's buffer.
                Ok(false) if n == whole => self.open_chunk(c, part),
                Ok(false) => self.with_chunk(c, |plain| part.copy_from_slice(&plain[lo..lo + n])),
                Err(e) => Err(e),
            };
            if let Err(e) = r {
                // The chunks before this one verified, and a caller that
                // ignores the error must not find a partial answer.
                dst.fill(0);
                return Err(e);
            }
            at += n as u64;
            done += n;
        }
        Ok(())
    }

    /// Lent where every chunk of the range is kept, each decrypted here if
    /// it was not yet. `None` for a reader that keeps nothing, for a range
    /// past what it may keep, and for a chunk that fails its check: the
    /// `read_at` a caller falls back to says which.
    #[cfg(not(target_family = "wasm"))]
    fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
        let k = self.kept.as_ref()?;
        let end = off
            .checked_add(len as u64)
            .filter(|&e| e <= self.hdr.plain_len)?;
        if len == 0 {
            return Some(&[]);
        }
        // With every chunk kept, which is where a reader of a whole object
        // ends up, a borrow is this one load and no arithmetic.
        if !k.whole.load(Ordering::Acquire) {
            let (first, last) = (self.per.of(off).0, self.per.of(end - 1).0);
            // A short range is as cheap to walk as to look up, and is
            // neither looked up nor remembered.
            let long = last - first + 1 >= KNOWN_MIN;
            if !(long && k.knows(first, last)) {
                // The pages from the first chunk not yet kept to the
                // range's end, in one call, once.
                let (mut fits, mut fresh) = (false, long);
                for c in first..=last {
                    #[cfg(test)]
                    k.walked.fetch_add(1, Ordering::Relaxed);
                    if k.state[c as usize].load(Ordering::Acquire) != READY {
                        // None of a range there is no room for whole.
                        if !std::mem::replace(&mut fits, true) && !self.keeps(c, last) {
                            return None;
                        }
                        if std::mem::take(&mut fresh) {
                            k.populate(self.hdr.plain_off(c), end);
                        }
                        if !self.keep(c).ok()? {
                            return None;
                        }
                    }
                }
                if long {
                    k.note(first, last);
                }
            }
        }
        // SAFETY: every chunk of the range is `READY`: its state said so,
        // or `knows` of the range, or `whole` of them all.
        Some(unsafe { k.lend(off, len) })
    }

    // The advice that names no offset goes to the stored object, whose
    // pages are the ones a read faults; the calls that name one are left as
    // a source with no mapping answers them.
    fn advise_random(&self) {
        self.src.advise_random();
    }
    fn advise_normal(&self) {
        self.src.advise_normal();
    }
    fn advise_dontneed(&self) {
        self.src.advise_dontneed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytes::{SliceBytes, VecBytes};
    use std::sync::atomic::AtomicU64;

    /// A stand-in cipher, for the envelope's own arithmetic: a keystream and
    /// a tag that are each a function of the key, the nonce, the associated
    /// data and the bytes, so that a tag made under one of them fails under
    /// any other. It counts what it decrypts, and panics at a call it is
    /// told to. Not a cipher anyone may use.
    struct Toy {
        key: u64,
        decrypts: AtomicU64,
        panic_at: AtomicU64,
    }

    impl Toy {
        fn new(key: u64) -> Toy {
            Toy {
                key,
                decrypts: AtomicU64::new(0),
                panic_at: AtomicU64::new(u64::MAX),
            }
        }
        fn stream(&self, nonce: &[u8; NONCE], buf: &mut [u8]) {
            let mut s = mix(self.key | 1, nonce);
            for b in buf {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                *b ^= s as u8;
            }
        }
        fn tag(&self, nonce: &[u8; NONCE], aad: &[u8], body: &[u8]) -> [u8; TAG] {
            let a = mix(mix(mix(self.key, nonce), aad), body);
            let b = mix(a, &(aad.len() as u64).to_le_bytes());
            let mut t = [0u8; TAG];
            t[..8].copy_from_slice(&a.to_le_bytes());
            t[8..].copy_from_slice(&b.to_le_bytes());
            t
        }
    }

    fn mix(mut h: u64, bytes: &[u8]) -> u64 {
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        h ^ (h >> 29)
    }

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
            let call = self.decrypts.fetch_add(1, Ordering::Relaxed);
            assert!(
                call != self.panic_at.load(Ordering::Relaxed),
                "the cipher was told to"
            );
            let ok = self.tag(nonce, aad, buf) == *tag;
            // Decrypts whatever the verdict, as the trait allows: the reader
            // is what keeps a failed chunk's bytes from the caller.
            self.stream(nonce, buf);
            ok
        }
    }

    /// The geometry the tests are written in, a chunk shift of nine: a
    /// stored chunk, the plaintext in one, and where the chunks start.
    const S: usize = 512;
    const C: usize = S - TAG;
    const D: usize = DATA_START as usize;

    /// The ways a reader holds what it decrypts: all of it, none of it, and
    /// two chunks with a little over.
    const KEEPS: [u64; 3] = [u64::MAX, 0, 2 * C as u64 + 108];

    /// A reader whose bound counts bytes, as pages of one byte, so that a
    /// bound of a few of these small chunks is one.
    fn open<B: Bytes>(src: B, key: u64, keep: u64) -> Result<Encrypted<B, Toy>> {
        let opts = ReadOptions { keep_bytes: keep };
        let page = COUNTED_PAGE.replace(1);
        let opened = Encrypted::open_with(src, Toy::new(key), &opts);
        COUNTED_PAGE.set(page);
        Ok(opened?)
    }

    fn plain(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    fn envelope(p: &[u8], shift: u32, id: u8, key: u64) -> Vec<u8> {
        let mut out = Vec::new();
        let opts = EncryptOptions {
            chunk_shift: shift,
            key_id: 9,
        };
        encrypt_with_id(
            &SliceBytes(p),
            &mut out,
            &Toy::new(key),
            &opts,
            [id; 16],
            &[],
        )
        .unwrap();
        out
    }

    fn read_whole<B: Bytes>(e: &B) -> Result<Vec<u8>> {
        let mut v = vec![0xEEu8; e.len() as usize];
        e.read_at(0, &mut v)?;
        Ok(v)
    }

    #[test]
    fn a_header_survives_its_encoding_and_says_what_it_holds() {
        let h = Header::new(5000, 9, [3; 16], 77).unwrap();
        assert_eq!(Header::parse(&h.encode()).unwrap(), h);
        assert_eq!((h.plain_len(), h.chunk_len(), h.key_id()), (5000, 496, 77));
        assert_eq!(
            h.stored_chunk(),
            512,
            "a chunk and its tag are the shift's bytes"
        );
        assert_eq!(h.id(), &[3; 16]);
        assert_eq!(h.chunks(), 11, "ten whole chunks and a part of one");
        assert_eq!(h.stored_len(), 4096 + 5000 + 11 * 16);
        assert_eq!(h.open_probe(), 4096 + 512, "the header's page and a chunk");
        // At a page or more a chunk, every chunk starts on a page.
        let paged = Header::new(100_000, 12, [0; 16], 0).unwrap();
        assert_eq!(paged.chunk_len(), 4080);
        assert!((0..paged.chunks()).all(|c| paged.stored_off(c).is_multiple_of(4096)));
        assert_eq!(
            paged.stored_range(4079, 2),
            (4096, 8192),
            "two chunks, two pages"
        );
        // No bytes is one chunk of none, and the probe is the whole of it.
        let empty = Header::new(0, 12, [0; 16], 0).unwrap();
        assert_eq!((empty.chunks(), empty.stored_len()), (1, 4096 + 16));
        assert_eq!(empty.open_probe(), empty.stored_len());
        // A length on a chunk boundary has no part chunk after it.
        assert_eq!(Header::new(992, 9, [0; 16], 0).unwrap().chunks(), 2);
    }

    #[test]
    fn a_header_that_cannot_be_an_envelope_is_refused_and_never_panics() {
        let good = Header::new(5000, 12, [1; 16], 0).unwrap().encode();
        assert!(Header::parse(&good).is_ok());
        assert!(Header::parse(&good[..47]).is_err(), "a byte short");
        for (at, what) in [(0, "magic"), (8, "version"), (12, "shift")] {
            let mut b = good;
            b[at] ^= 0x40;
            assert!(Header::parse(&b).is_err(), "{what}");
        }
        for shift in [0, MIN_CHUNK_SHIFT - 1, MAX_CHUNK_SHIFT + 1, u32::MAX] {
            assert!(Header::new(1, shift, [0; 16], 0).is_err(), "shift {shift}");
        }
        // More chunks than the nonce's four bytes count, and a stored length
        // past what a u64 holds.
        assert!(Header::new(u64::MAX, MIN_CHUNK_SHIFT, [0; 16], 0).is_err());
        assert!(Header::new(u64::MAX, MAX_CHUNK_SHIFT, [0; 16], 0).is_err());
        assert!(Header::new((496u64 << 32) + 1, 9, [0; 16], 0).is_err());
        assert!(Header::new(496u64 << 32, 9, [0; 16], 0).is_ok());
        // Every header of forty-eight bytes parses to an answer.
        let mut seed = 1u64;
        for _ in 0..20_000 {
            let mut b = good;
            for x in b.iter_mut().skip(8) {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                *x = (seed >> 33) as u8;
            }
            if let Ok(h) = Header::parse(&b) {
                assert!(h.stored_len() >= DATA_START + TAG as u64);
            }
        }
    }

    /// The multiply that stands for a divide is the divide, for every chunk
    /// length a header can name and every offset one can hold.
    #[test]
    fn a_chunk_is_found_without_a_divide_and_is_the_one_a_divide_finds() {
        let mut seed = 7u64;
        for shift in MIN_CHUNK_SHIFT..=MAX_CHUNK_SHIFT {
            let d = (1u64 << shift) - TAG as u64;
            let per = Per::new(d);
            let top = (1u64 << 56) - 1;
            let check = |n: u64| assert_eq!(per.of(n), (n / d, (n % d) as usize), "{n} by {d}");
            let last = top / d * d;
            for n in [
                0,
                1,
                d - 1,
                d,
                d + 1,
                2 * d - 1,
                2 * d,
                top - 1,
                top,
                last,
                last - 1,
            ] {
                check(n);
            }
            for _ in 0..20_000 {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let q = (seed >> 8) % (top / d);
                for n in [q * d, q * d + d - 1, (seed >> 8) & top] {
                    check(n);
                }
            }
        }
    }

    #[test]
    fn every_range_reads_as_the_plaintext_does() {
        for keep in KEEPS {
            for shift in [9, 10, 12] {
                let c = (1usize << shift) - TAG;
                for n in [0, 1, c - 1, c, c + 1, 3 * c, 3 * c + 7] {
                    let p = plain(n);
                    let stored = envelope(&p, shift, 5, 11);
                    assert_eq!(
                        stored.len() as u64,
                        Header::parse(&stored).unwrap().stored_len()
                    );
                    let e = open(SliceBytes(&stored), 11, keep).unwrap();
                    let what = format!("shift {shift}, {n} bytes, keeping {keep}");
                    assert_eq!(e.len(), n as u64);
                    let edges = [
                        0,
                        1,
                        c - 1,
                        c,
                        c + 1,
                        2 * c - 1,
                        2 * c,
                        n.saturating_sub(1),
                        n,
                    ];
                    for &a in edges.iter().filter(|&&a| a <= n) {
                        for &b in edges.iter().filter(|&&b| b >= a && b <= n) {
                            let mut got = vec![0u8; b - a];
                            e.read_at(a as u64, &mut got).unwrap();
                            assert_eq!(got, p[a..b], "{a}..{b}, {what}");
                            // Lent, it is the same bytes; and a reader that
                            // keeps nothing lends nothing.
                            match e.slice_at(a as u64, b - a) {
                                Some(lent) => assert_eq!(lent, &p[a..b], "lent {a}..{b}, {what}"),
                                None => assert!(keep != u64::MAX || n == 0, "{a}..{b}, {what}"),
                            }
                            assert!(keep != 0 || e.slice_at(a as u64, b - a).is_none());
                        }
                    }
                    assert_eq!(read_whole(&e).unwrap(), p, "whole, {what}");
                    assert!(e.kept_bytes() <= keep.min(n as u64), "{what}");
                    let mut one = [0u8; 1];
                    assert!(e.read_at(n as u64, &mut one).is_err(), "past the end");
                    assert!(
                        e.read_at(u64::MAX, &mut one).is_err(),
                        "an offset that wraps"
                    );
                    assert!(e.slice_at(n as u64, 1).is_none(), "lent past the end");
                    assert!(
                        e.slice_at(u64::MAX, 2).is_none(),
                        "lent at an offset that wraps"
                    );
                }
            }
        }
    }

    /// Every bit of a stored object is one the open or the read refuses,
    /// the zeroes after the header among them, however the reader holds
    /// what it reads; and nothing of a changed object is lent.
    #[test]
    fn a_changed_bit_anywhere_is_refused() {
        let p = plain(3 * C + 100);
        let stored = envelope(&p, 9, 5, 11);
        for keep in KEEPS {
            let whole =
                |bytes: &[u8]| open(SliceBytes(bytes), 11, keep).and_then(|e| read_whole(&e));
            assert_eq!(whole(&stored).unwrap(), p, "the control reads");
            for at in 0..stored.len() {
                for bit in [0x01, 0x80] {
                    let mut bad = stored.clone();
                    bad[at] ^= bit;
                    assert!(
                        whole(&bad).is_err(),
                        "byte {at} bit {bit:#x} read as if unchanged"
                    );
                    if let Ok(e) = open(SliceBytes(&bad), 11, keep) {
                        assert!(e.slice_at(0, p.len()).is_none(), "byte {at} lent");
                    };
                }
            }
        }
    }

    #[test]
    fn a_chunk_moved_or_borrowed_is_refused() {
        let p = plain(4 * C);
        let stored = envelope(&p, 9, 5, 11);
        let chunk = |i: usize| D + i * S..D + (i + 1) * S;
        let (third, fourth) = (2 * C as u64, 3 * C as u64);
        for keep in KEEPS {
            let read = |bytes: &[u8], off: u64| {
                let e = open(SliceBytes(bytes), 11, keep)?;
                assert!(e.slice_at(off, 8).is_none() || bytes == stored, "lent");
                let mut b = [0u8; 8];
                e.read_at(off, &mut b)
            };
            assert!(
                read(&stored, third).is_ok() && read(&stored, fourth).is_ok(),
                "the control"
            );

            // Two chunks of one object, each in the other's place.
            let mut swapped = stored.clone();
            swapped[chunk(2)].copy_from_slice(&stored[chunk(3)]);
            swapped[chunk(3)].copy_from_slice(&stored[chunk(2)]);
            assert!(read(&swapped, third).is_err() && read(&swapped, fourth).is_err());

            // The same chunk of another object under the same key: another id.
            let other = envelope(&p, 9, 6, 11);
            let mut spliced = stored.clone();
            spliced[chunk(2)].copy_from_slice(&other[chunk(2)]);
            assert!(read(&spliced, third).is_err());

            // The same id over a plaintext one byte longer: the same nonces,
            // and a header every tag was made over that says another length.
            let longer = envelope(&plain(4 * C + 1), 9, 5, 11);
            let mut grown = stored.clone();
            grown[chunk(2)].copy_from_slice(&longer[chunk(2)]);
            assert!(read(&grown, third).is_err());

            // Another key id is another header.
            let mut renamed = stored.clone();
            renamed[40] ^= 1;
            assert!(read(&renamed, 0).is_err());
        }
    }

    #[test]
    fn an_object_cut_short_or_grown_is_refused_at_open() {
        let p = plain(4 * C);
        let stored = envelope(&p, 9, 5, 11);
        for keep in KEEPS {
            let open = |bytes: &[u8]| open(SliceBytes(bytes), 11, keep).map(|_| ());
            assert!(open(&stored).is_ok(), "the control");
            assert!(open(&stored[..stored.len() - 1]).is_err(), "a byte short");
            assert!(open(&stored[..stored.len() - S]).is_err(), "a chunk short");
            assert!(open(&stored[..40]).is_err(), "less than a header");
            assert!(open(&stored[..D]).is_err(), "a header and no chunk");
            assert!(open(&[]).is_err(), "nothing");
            let mut longer = stored.clone();
            longer.push(0);
            assert!(open(&longer).is_err(), "a byte long");

            // A chunk short with the header's length rewritten to agree: the
            // stored length is right, and the first chunk's tag is over the
            // header as it was.
            let mut cut = stored[..stored.len() - S].to_vec();
            cut[16..24].copy_from_slice(&(3 * C as u64).to_le_bytes());
            assert_eq!(cut.len() as u64, Header::parse(&cut).unwrap().stored_len());
            assert!(open(&cut).is_err());

            // An envelope of no bytes is not one a header alone can forge.
            let empty = envelope(&[], 9, 5, 11);
            assert!(open(&empty).is_ok(), "the control");
            let mut forged = stored[..D + TAG].to_vec();
            forged[16..24].copy_from_slice(&0u64.to_le_bytes());
            assert!(open(&forged).is_err());
        }
    }

    #[test]
    fn the_wrong_key_is_refused_at_open() {
        let stored = envelope(&plain(2000), 9, 5, 11);
        for keep in KEEPS {
            assert!(open(SliceBytes(&stored), 11, keep).is_ok());
            assert!(open(SliceBytes(&stored), 12, keep).is_err());
        }
    }

    /// A source that answers reads and lends nothing, counts them, and can
    /// be made to change a byte after the open.
    struct Copying {
        data: Vec<u8>,
        flip: Cell<Option<usize>>,
        reads: Cell<usize>,
    }

    impl Copying {
        fn new(data: Vec<u8>) -> Copying {
            Copying {
                data,
                flip: Cell::new(None),
                reads: Cell::new(0),
            }
        }
    }

    impl Bytes for Copying {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()> {
            self.reads.set(self.reads.get() + 1);
            SliceBytes(&self.data).read_at(off, dst)?;
            if let Some(at) = self.flip.get() {
                if let Some(i) = at.checked_sub(off as usize).filter(|&i| i < dst.len()) {
                    dst[i] ^= 1;
                }
            }
            Ok(())
        }
    }

    #[test]
    fn a_failed_read_hands_back_zeroes_and_not_a_part_of_the_answer() {
        let p = plain(4 * C);
        let third = 2 * C as u64;
        for keep in KEEPS {
            let e = open(Copying::new(envelope(&p, 9, 5, 11)), 11, keep).unwrap();
            // A byte of the third chunk's ciphertext changes under the
            // reader: the two chunks before it verify, and none of them is
            // handed back.
            e.source().flip.set(Some(D + 2 * S + 5));
            let mut got = vec![0xEEu8; p.len()];
            assert!(e.read_at(0, &mut got).is_err());
            assert!(
                got.iter().all(|&b| b == 0),
                "a refused read left bytes behind"
            );
            assert!(e.slice_at(third, 10).is_none(), "a refused chunk lent");
            // And the chunk refused is not remembered as read, or kept, and
            // what the cipher made of it is not left where a kept chunk goes.
            let mut one = [0xEEu8; 1];
            assert!(e.read_at(third + 9, &mut one).is_err());
            assert_eq!(one, [0]);
            if let Some(k) = &e.kept {
                // SAFETY: the mapping is the plaintext's length, and nothing
                // is writing the chunk: the read that tried has returned.
                let left = unsafe { std::slice::from_raw_parts(k.map.as_ptr().add(2 * C), C) };
                assert!(
                    left.iter().all(|&b| b == 0),
                    "a refused chunk's bytes left in place"
                );
            }
            let held = e.kept_bytes();
            assert!(held <= third, "a refused chunk counted as kept: {held}");
            e.source().flip.set(None);
            e.read_at(third + 9, &mut one).unwrap();
            assert_eq!(one[0], p[2 * C + 9]);
            assert_eq!(
                read_whole(&e).unwrap(),
                p,
                "and the object reads once it is itself"
            );
        }
    }

    #[test]
    fn a_reader_that_keeps_nothing_decrypts_a_run_of_reads_in_one_chunk_once() {
        let p = plain(4 * C);
        let e = open(Copying::new(envelope(&p, 9, 5, 11)), 11, 0).unwrap();
        let opened = e.source().reads.get();
        assert_eq!(opened, 2, "the header's page and the first chunk");
        let mut b = [0u8; 16];
        for off in [0u64, 100, 480] {
            e.read_at(off, &mut b).unwrap();
            assert_eq!(b, p[off as usize..off as usize + 16]);
        }
        assert_eq!(
            e.source().reads.get(),
            opened,
            "the open's chunk served them"
        );
        for off in [600u64, 700, 900] {
            e.read_at(off, &mut b).unwrap();
        }
        assert_eq!(e.source().reads.get(), opened + 1, "one read for three");
        assert_eq!(e.aead.decrypts.load(Ordering::Relaxed), 2);
        // A walk of pieces that lie across the two chunks, which is how a
        // block's values are read, decrypts neither again.
        for off in [480u64, 490, 485, 100, 495, 600, 488] {
            e.read_at(off, &mut b).unwrap();
            assert_eq!(b, p[off as usize..off as usize + 16]);
        }
        assert_eq!(
            e.aead.decrypts.load(Ordering::Relaxed),
            2,
            "two chunks, each once"
        );
        // A whole chunk goes to the caller's buffer and is not remembered:
        // the part of it read next is decrypted again.
        let mut whole = [0u8; C];
        e.read_at(2 * C as u64, &mut whole).unwrap();
        assert_eq!(whole, p[2 * C..3 * C]);
        e.read_at(2 * C as u64 + 6, &mut b).unwrap();
        assert_eq!(e.aead.decrypts.load(Ordering::Relaxed), 4);
        assert_eq!(e.kept_bytes(), 0);
    }

    /// The thread's remembered chunk is one reader's: two objects read turn
    /// about at the same chunk never answer each other's bytes.
    #[test]
    fn two_readers_on_one_thread_keep_their_own_chunks() {
        let (pa, pb) = (
            plain(2000),
            plain(2000).iter().map(|b| !b).collect::<Vec<u8>>(),
        );
        let (sa, sb) = (envelope(&pa, 9, 5, 11), envelope(&pb, 9, 6, 11));
        for keep in KEEPS {
            let a = open(SliceBytes(&sa), 11, keep).unwrap();
            let b = open(SliceBytes(&sb), 11, keep).unwrap();
            let mut got = [0u8; 32];
            for _ in 0..3 {
                for off in [10u64, 700, 1500] {
                    a.read_at(off, &mut got).unwrap();
                    assert_eq!(got, pa[off as usize..off as usize + 32]);
                    b.read_at(off, &mut got).unwrap();
                    assert_eq!(got, pb[off as usize..off as usize + 32]);
                }
            }
        }
    }

    /// A reader over a reader: the inner one's chunk displaces the outer's
    /// in the thread's buffers while the outer is filling them.
    #[test]
    fn an_envelope_inside_an_envelope_reads() {
        let p = plain(5000);
        let inner = envelope(&p, 9, 5, 11);
        let outer = envelope(&inner, 10, 6, 12);
        let part = KEEPS[2];
        for (keep_outer, keep_inner) in [(0, 0), (0, u64::MAX), (u64::MAX, 0), (part, part)] {
            let e = open(
                open(SliceBytes(&outer), 12, keep_outer).unwrap(),
                11,
                keep_inner,
            )
            .unwrap();
            let mut got = [0u8; 100];
            for off in [0u64, 500, 1000, 4900, 30, 2047] {
                e.read_at(off, &mut got).unwrap();
                assert_eq!(got, p[off as usize..off as usize + 100], "at {off}");
            }
            assert_eq!(read_whole(&e).unwrap(), p);
        }
    }

    /// A read touches the stored bytes `stored_range` names and no others,
    /// and an open the probe.
    #[test]
    fn a_read_touches_the_stored_range_it_was_planned_as() {
        struct Recording<'a>(&'a [u8], std::cell::RefCell<Vec<(u64, u64)>>);
        impl Bytes for Recording<'_> {
            fn len(&self) -> u64 {
                self.0.len() as u64
            }
            fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()> {
                self.1.borrow_mut().push((off, dst.len() as u64));
                SliceBytes(self.0).read_at(off, dst)
            }
        }
        let p = plain(9 * C + 40);
        let stored = envelope(&p, 9, 5, 11);
        let h = Header::parse(&stored).unwrap();
        let span = |log: &[(u64, u64)]| {
            let lo = log.iter().map(|r| r.0).min().unwrap();
            (lo, log.iter().map(|r| r.0 + r.1).max().unwrap() - lo)
        };
        let c = C as u64;
        for keep in [0, u64::MAX] {
            for (off, len) in [
                (600, 10),
                (900, 200),
                (c, 8 * c + 40),
                (9 * c - 5, 45),
                (4 * c, c),
            ] {
                // A reader of its own for each, so that nothing is held
                // from the read before but the first chunk.
                let e = open(Recording(&stored, Default::default()), 11, keep).unwrap();
                let opened = std::mem::take(&mut *e.source().1.borrow_mut());
                assert_eq!(span(&opened), (0, h.open_probe()));
                e.read_at(off, &mut vec![0u8; len as usize]).unwrap();
                let log = std::mem::take(&mut *e.source().1.borrow_mut());
                assert_eq!(span(&log), h.stored_range(off, len), "{len} bytes at {off}");
                assert_eq!(
                    log.iter().map(|r| r.1).sum::<u64>(),
                    h.stored_range(off, len).1,
                    "each stored byte once"
                );
                assert_eq!(
                    log.len() as u64,
                    (off + len - 1) / c - off / c + 1,
                    "a read a chunk"
                );
            }
        }
        let (d, s) = (D as u64, S as u64);
        assert_eq!(h.stored_range(0, c), (d, s));
        assert_eq!(h.stored_range(c - 1, 2), (d, 2 * s));
        assert_eq!(h.stored_range(9 * c, 40), (d + 9 * s, 56), "the part chunk");
        assert_eq!(h.stored_range(10, 0), (0, 0), "nothing asked");
        assert_eq!(h.stored_range(9 * c + 32, 9), (0, 0), "past the end");
        assert_eq!(h.stored_range(u64::MAX, 2), (0, 0), "an offset that wraps");
    }

    /// The stored object shows nothing of what it holds, and two envelopes
    /// of one plaintext share nothing but their header's first words.
    #[test]
    fn the_stored_bytes_are_not_the_plaintext() {
        let p = vec![0xABu8; 4096];
        let a = envelope(&p, 9, 5, 11);
        let run = |bytes: &[u8]| {
            bytes
                .windows(8)
                .filter(|w| w.iter().all(|&b| b == 0xAB))
                .count()
        };
        assert_eq!(
            run(&a[D..]),
            0,
            "a run of the plaintext's byte in the ciphertext"
        );
        // The ciphertext alone, without the tags: those differ by the
        // header they cover whatever the nonce is.
        let b = envelope(&p, 9, 6, 11);
        assert_ne!(a[D..D + C], b[D..D + C], "another id is another keystream");
        assert_ne!(a[D..D + C], a[D + S..D + S + C], "and another chunk too");
        assert!(
            a[Header::LEN..D].iter().all(|&x| x == 0),
            "zeroes to the first chunk"
        );
    }

    #[cfg(unix)]
    #[test]
    fn two_envelopes_of_one_plaintext_have_ids_of_their_own() {
        let p = plain(1000);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        let opts = EncryptOptions::default();
        let ha = encrypt(&SliceBytes(&p), &mut a, &Toy::new(1), &opts).unwrap();
        let hb = encrypt(&SliceBytes(&p), &mut b, &Toy::new(1), &opts).unwrap();
        assert_ne!(ha.id(), hb.id());
        assert_ne!(ha.id(), &[0u8; 16], "an id nobody drew");
        assert_eq!(ha.chunk_shift(), DEFAULT_CHUNK_SHIFT);
        assert_eq!(read_whole(&open(SliceBytes(&a), 1, 0).unwrap()).unwrap(), p);
    }

    /// The writer hands its sink a megabyte at a time, each at a megabyte's
    /// offset, whatever the chunk: the envelope is the same bytes either way.
    #[test]
    fn the_writer_writes_whole_megabytes() {
        struct Pieces(Vec<usize>, Vec<u8>);
        impl Write for Pieces {
            fn write(&mut self, buf: &[u8]) -> Result<usize> {
                self.0.push(buf.len());
                self.1.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let p = plain((5 << 19) + 77);
        for shift in [9, 12, 21] {
            let mut out = Pieces(Vec::new(), Vec::new());
            let opts = EncryptOptions {
                chunk_shift: shift,
                key_id: 0,
            };
            let h = encrypt_with_id(&SliceBytes(&p), &mut out, &Toy::new(3), &opts, [8; 16], &[])
                .unwrap();
            assert_eq!(out.1.len() as u64, h.stored_len());
            let (last, whole) = out.0.split_last().unwrap();
            assert!(
                whole.len() >= 2 && whole.iter().all(|&n| n == 1 << 20),
                "shift {shift}: {:?}",
                out.0
            );
            assert!(*last < 1 << 20);
            assert_eq!(
                read_whole(&open(SliceBytes(&out.1), 3, 0).unwrap()).unwrap(),
                p
            );
        }
    }

    // --------------------------------------------------- what a reader keeps --

    /// A kept chunk is decrypted once, read from the source once, and lent
    /// from the same place every time after.
    #[test]
    fn a_kept_chunk_is_decrypted_once_and_lent_from_then_on() {
        let p = plain(6 * C + 40);
        let e = open(Copying::new(envelope(&p, 9, 5, 11)), 11, u64::MAX).unwrap();
        let count = |e: &Encrypted<Copying, Toy>| {
            (
                e.aead.decrypts.load(Ordering::Relaxed),
                e.source().reads.get() as u64,
            )
        };
        assert_eq!(
            count(&e),
            (1, 2),
            "the first chunk, and the header's page before it"
        );
        assert_eq!(e.kept_bytes(), C as u64);

        let a = e.slice_at(700, 900).expect("lent").as_ptr();
        assert_eq!(e.slice_at(700, 900).unwrap(), &p[700..1600]);
        assert_eq!(count(&e), (4, 5), "chunks one to three, once each");
        assert_eq!(e.kept_bytes(), 4 * C as u64);
        let mut got = vec![0u8; 900];
        for _ in 0..3 {
            e.read_at(700, &mut got).unwrap();
            assert_eq!(got, p[700..1600]);
            assert_eq!(
                e.slice_at(700, 900).unwrap().as_ptr(),
                a,
                "lent from the same place"
            );
            assert_eq!(e.slice_at(10, 20).unwrap(), &p[10..30], "the open's chunk");
        }
        assert_eq!(count(&e), (4, 5), "nothing decrypted or read again");

        assert_eq!(read_whole(&e).unwrap(), p);
        assert_eq!(e.slice_at(0, p.len()).unwrap(), &p[..]);
        assert_eq!(count(&e), (7, 8), "the three chunks left");
        assert_eq!(
            e.kept_bytes(),
            p.len() as u64,
            "the whole plaintext, and no more"
        );
        assert_eq!(
            e.slice_at(p.len() as u64, 0),
            Some(&[][..]),
            "no bytes at the end"
        );
    }

    /// Under a bound a reader keeps the chunks touched first, while they
    /// fit, and reads the rest as a reader that keeps nothing does.
    #[test]
    fn a_bound_keeps_the_chunks_that_fit_and_reads_the_rest() {
        let p = plain(3 * C + 40);
        let c = C as u64;
        // Room for two whole chunks and sixty bytes.
        let stored = envelope(&p, 9, 5, 11);
        let e = open(SliceBytes(&stored), 11, 2 * c + 60).unwrap();
        assert_eq!(e.kept_bytes(), c, "the open's chunk");
        assert_eq!(
            e.slice_at(2 * c + 6, 100).unwrap(),
            &p[2 * C + 6..2 * C + 106],
            "the third fits"
        );
        assert_eq!(e.kept_bytes(), 2 * c);
        // The second does not, and neither does a range it is part of.
        assert!(e.slice_at(c + 100, 10).is_none());
        assert!(e.slice_at(0, 2 * C + 100).is_none());
        assert_eq!(e.kept_bytes(), 2 * c, "a chunk refused room took none");
        let before = e.aead.decrypts.load(Ordering::Relaxed);
        let mut got = [0u8; 10];
        for _ in 0..2 {
            let mut whole = [0u8; C];
            e.read_at(c, &mut whole).unwrap();
            assert_eq!(whole, p[C..2 * C]);
            e.read_at(100, &mut got).unwrap();
            assert_eq!(got, p[100..110], "a kept chunk between");
        }
        assert_eq!(
            e.aead.decrypts.load(Ordering::Relaxed),
            before + 2,
            "decrypted at each read"
        );
        // A chunk there is no room for is not so much as claimed: the bound
        // is looked at first, so a reader at its bound takes nothing a
        // reader beside it would have to wait on.
        let k = e.kept.as_ref().unwrap();
        assert_eq!(
            k.claims.load(Ordering::Relaxed),
            2,
            "the two chunks kept, and no other"
        );
        // And with that look away, the claim itself holds the bound: the
        // chunk is given back, and nothing is counted or lent.
        k.no_look.store(true, Ordering::Relaxed);
        assert!(e.slice_at(c + 100, 10).is_none());
        e.read_at(c + 100, &mut got).unwrap();
        assert_eq!(got, p[C + 100..C + 110]);
        assert_eq!(
            k.claims.load(Ordering::Relaxed),
            4,
            "claimed twice, and given back"
        );
        assert_eq!(e.kept_bytes(), 2 * c);
        k.no_look.store(false, Ordering::Relaxed);
        // The last chunk is forty bytes, and those fit.
        assert_eq!(e.slice_at(3 * c, 40).unwrap(), &p[3 * C..]);
        assert_eq!(e.kept_bytes(), 2 * c + 40);
        assert_eq!(read_whole(&e).unwrap(), p);
        assert_eq!(e.kept_bytes(), 2 * c + 40, "and nothing past the bound");
    }

    /// Threads that reach a chunk together: one decrypts it, the others
    /// wait, and all of them read the same bytes.
    #[test]
    fn threads_decrypt_each_chunk_once_between_them() {
        let p = plain(64 * C + 9);
        let stored = envelope(&p, 9, 5, 11);
        for _ in 0..20 {
            let e = open(SliceBytes(&stored), 11, u64::MAX).unwrap();
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|s| {
                for t in 0..8usize {
                    let (e, p, start) = (&e, &p, &start);
                    s.spawn(move || {
                        start.wait();
                        for i in 0..65usize {
                            // Each thread in an order of its own.
                            let c = (i * (2 * t + 1) + t) % 65;
                            let (a, b) = (c * C, ((c + 1) * C).min(p.len()));
                            if t % 2 == 0 {
                                assert_eq!(e.slice_at(a as u64, b - a).unwrap(), &p[a..b]);
                            } else {
                                let mut got = vec![0u8; b - a];
                                e.read_at(a as u64, &mut got).unwrap();
                                assert_eq!(got, p[a..b]);
                            }
                        }
                    });
                }
            });
            assert_eq!(
                e.aead.decrypts.load(Ordering::Relaxed),
                65,
                "a chunk decrypted twice"
            );
            assert_eq!(e.kept_bytes(), p.len() as u64);
            assert_eq!(
                e.slice_at(0, p.len()).unwrap(),
                &p[..],
                "and the whole of it is lent"
            );
        }
    }

    /// A cipher that panics inside a chunk leaves the chunk as it was
    /// before: nobody waits on it for good, and its room is given back.
    #[test]
    fn a_cipher_that_panics_leaves_its_chunk_to_the_next_reader() {
        let p = plain(4 * C);
        let stored = envelope(&p, 9, 5, 11);
        let e = open(SliceBytes(&stored), 11, KEEPS[2]).unwrap();
        e.aead.panic_at.store(1, Ordering::Relaxed);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            e.slice_at(600, 10).is_some()
        }));
        assert!(r.is_err(), "the cipher was to panic");
        assert_eq!(e.kept_bytes(), C as u64, "the chunk's room came back");
        let held = |e: &Encrypted<SliceBytes, Toy>| {
            let b = e.kept.as_ref().unwrap().bound.as_ref().unwrap();
            b.held.load(Ordering::Relaxed)
        };
        assert_eq!(held(&e), C as u64, "and the bound's");
        e.aead.panic_at.store(u64::MAX, Ordering::Relaxed);
        assert_eq!(
            e.slice_at(600, 10).unwrap(),
            &p[600..610],
            "and the chunk is not left taken"
        );
        assert_eq!(e.kept_bytes(), 2 * C as u64);
    }

    /// The kept mapping's pages the kernel holds now, by number.
    #[cfg(target_os = "linux")]
    fn there(e: &Encrypted<SliceBytes, Toy>) -> std::collections::BTreeSet<usize> {
        let k = e.kept.as_ref().unwrap();
        let page = crate::bytes::os_page_size();
        let mut vec = vec![0u8; k.map.len().div_ceil(page)];
        // SAFETY: the mapping lives as long as the reader, and `vec` has a
        // byte for each of its pages.
        let rc = unsafe { libc::mincore(k.map.as_mut_ptr().cast(), k.map.len(), vec.as_mut_ptr()) };
        assert_eq!(rc, 0);
        (0..vec.len()).filter(|&i| vec[i] & 1 != 0).collect()
    }

    /// The pages the kept chunks lie on, by number.
    #[cfg(target_os = "linux")]
    fn lain_on(e: &Encrypted<SliceBytes, Toy>) -> std::collections::BTreeSet<usize> {
        let k = e.kept.as_ref().unwrap();
        let page = crate::bytes::os_page_size();
        let one = e.hdr.chunk_plain_len(0);
        let kept = (0..k.state.len()).filter(|&c| k.state[c].load(Ordering::Acquire) == READY);
        let on = |c: usize| c * one / page..((c + 1) * one).min(k.map.len()).div_ceil(page);
        kept.flat_map(on).collect()
    }

    /// The pages a reader just opened has that no chunk of it lies on: the
    /// kernel may map a large page over an end of the mapping as a mapping
    /// beside it is touched, until the reader's advice against them
    /// (`Kept::new`). None come after it.
    #[cfg(target_os = "linux")]
    fn strays(e: &Encrypted<SliceBytes, Toy>) -> std::collections::BTreeSet<usize> {
        let k = e.kept.as_ref().unwrap();
        let strays = &there(e) - &lain_on(e);
        let may = crate::bytes::may_be_resident(k.map.as_mut_ptr(), k.map.len(), 0..0);
        let came = strays.len() * crate::bytes::os_page_size();
        assert!(may.contains(&came), "{strays:?} came with the open");
        strays
    }

    /// The bytes of the kept mapping's pages the kernel holds now that the
    /// reader's chunks lie on, which are all it holds but `strays`.
    #[cfg(target_os = "linux")]
    fn resident(e: &Encrypted<SliceBytes, Toy>, strays: &std::collections::BTreeSet<usize>) -> u64 {
        let on = lain_on(e);
        assert_eq!(there(e), &on | strays, "the pages of the chunks kept");
        (on.len() * crate::bytes::os_page_size()) as u64
    }

    /// A long range is kept where there is room for the whole of it and
    /// read without a page taken where there is not, lent or copied, so
    /// that the room is the reads' that fit. Neither way of asking for
    /// pages changes an answer.
    #[cfg(target_os = "linux")]
    #[test]
    fn pages_asked_for_ahead_stay_inside_the_bound() {
        let p = plain(1 << 20);
        let stored = envelope(&p, 12, 5, 11);
        let page = crate::bytes::os_page_size() as u64;
        let keep_bytes = 16 * page;
        let bound = ReadOptions { keep_bytes };
        let e = Encrypted::open_with(SliceBytes(&stored), Toy::new(11), &bound).unwrap();
        let had = strays(&e);
        assert_eq!(
            (e.kept_bytes(), resident(&e, &had)),
            (4080, page),
            "the open's"
        );
        assert!(e.slice_at(0, p.len()).is_none(), "past the bound");
        assert_eq!(read_whole(&e).unwrap(), p);
        assert_eq!(
            (e.kept_bytes(), resident(&e, &had)),
            (4080, page),
            "none of it"
        );
        let n = keep_bytes as usize - 4096;
        assert_eq!(e.slice_at(100, n).unwrap(), &p[100..100 + n], "that fits");
        let came = resident(&e, &had);
        assert!(came <= keep_bytes, "{came} resident");
        let kept = e.kept_bytes() / 4080;
        let before = e.aead.decrypts.load(Ordering::Relaxed);
        assert_eq!(read_whole(&e).unwrap(), p, "what is kept, and the rest");
        let decrypted = e.aead.decrypts.load(Ordering::Relaxed) - before;
        assert_eq!(decrypted, (1u64 << 20).div_ceil(4080) - kept);

        let e = Encrypted::open_with(SliceBytes(&stored), Toy::new(11), &ReadOptions::default())
            .unwrap();
        assert_eq!(e.slice_at(4096, 300_000).unwrap(), &p[4096..304_096]);
        // Counted where it is asked for: the kernel holds a page the same
        // whether it was asked for or faulted in by the chunk's own write.
        let asked = e.kept.as_ref().unwrap().asked.load(Ordering::Relaxed);
        assert!(asked >= 300_000, "a long range is asked for whole");
        assert_eq!(e.slice_at(0, p.len()).unwrap(), &p[..]);
        assert_eq!(e.kept_bytes(), p.len() as u64);
    }

    /// Chunks kept apart lie on two pages each, and the bound counts both,
    /// once: what the kernel holds is what is counted.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_bound_is_of_the_pages_kept_chunks_lie_on() {
        let p = plain(1 << 20);
        let stored = envelope(&p, 12, 5, 11);
        let keep_bytes = 9 * crate::bytes::os_page_size() as u64;
        let bound = ReadOptions { keep_bytes };
        let e = Encrypted::open_with(SliceBytes(&stored), Toy::new(11), &bound).unwrap();
        let had = strays(&e);
        let held = || {
            let b = e.kept.as_ref().unwrap().bound.as_ref().unwrap();
            b.held.load(Ordering::Relaxed)
        };
        for c in (20..240).step_by(20) {
            let at = c * 4080 + 7;
            assert!(e.slice_at(at as u64, 9).is_none_or(|b| b == &p[at..at + 9]));
            assert_eq!(held(), resident(&e, &had), "after chunk {c}");
        }
        assert_eq!(held(), keep_bytes, "the bound is reached, and not passed");
        // The chunk beside a kept one lies on a page already counted and on
        // one more, which there is no room for.
        assert!(e.slice_at(21 * 4080, 9).is_none());
        assert_eq!(held(), resident(&e, &had));
    }

    /// A chunk given back takes with it the pages it alone lay on: a page a
    /// kept chunk lies on beside it stays counted.
    #[test]
    fn a_chunk_given_back_leaves_its_neighbours_page_counted() {
        let p = plain(20 * C);
        let stored = envelope(&p, 9, 5, 11);
        let page = crate::bytes::os_page_size() as u64;
        let bound = ReadOptions { keep_bytes: page };
        let e = Encrypted::open_with(SliceBytes(&stored), Toy::new(11), &bound).unwrap();
        e.aead.panic_at.store(1, Ordering::Relaxed);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            e.slice_at(600, 10).is_some()
        }));
        assert!(r.is_err(), "the cipher was to panic");
        let b = e.kept.as_ref().unwrap().bound.as_ref().unwrap();
        assert_eq!(b.held.load(Ordering::Relaxed), page.min(p.len() as u64));
        assert_eq!(e.kept_bytes(), C as u64);
    }

    /// Threads that keep chunks of one page and of pages beside it at once
    /// count each page once and come no further than the bound.
    #[cfg(target_os = "linux")]
    #[test]
    fn threads_that_keep_together_count_each_page_once() {
        let p = plain(1 << 20);
        let stored = envelope(&p, 9, 5, 11);
        let keep_bytes = 40 * crate::bytes::os_page_size() as u64;
        for _ in 0..20 {
            let bound = ReadOptions { keep_bytes };
            let e = Encrypted::open_with(SliceBytes(&stored), Toy::new(11), &bound).unwrap();
            let had = strays(&e);
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|s| {
                for t in 0..8 {
                    let (e, p, start) = (&e, &p, &start);
                    s.spawn(move || {
                        start.wait();
                        for c in (t..p.len() / C).step_by(8) {
                            let mut one = [0u8];
                            e.read_at((c * C) as u64, &mut one).unwrap();
                            assert_eq!(one[0], p[c * C]);
                        }
                    });
                }
            });
            let b = e.kept.as_ref().unwrap().bound.as_ref().unwrap();
            assert_eq!(b.held.load(Ordering::Relaxed), keep_bytes);
            assert_eq!(resident(&e, &had), keep_bytes);
        }
    }

    /// A reader that waits for a chunk another thread is filling from a slow
    /// source leaves the core, and its wait ends with the fill: with the
    /// chunk where that succeeds, and where it fails with the chunk filled by
    /// the reader that waited.
    #[test]
    fn a_wait_for_a_slow_fill_leaves_the_core_and_ends_with_it() {
        /// Holds the second chunk's first read until it is let go, and fails
        /// it then where it is told to.
        struct Slow {
            data: Vec<u8>,
            fails: bool,
            asked: std::sync::atomic::AtomicBool,
            go: std::sync::atomic::AtomicBool,
        }
        impl Bytes for Slow {
            fn len(&self) -> u64 {
                self.data.len() as u64
            }
            fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()> {
                if off == (D + S) as u64 && !self.asked.swap(true, Ordering::AcqRel) {
                    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
                    while !self.go.load(Ordering::Acquire) {
                        assert!(std::time::Instant::now() < end, "never let go");
                        std::hint::spin_loop();
                    }
                    if self.fails {
                        return Err(std::io::Error::other("the source failed"));
                    }
                }
                SliceBytes(&self.data).read_at(off, dst)
            }
        }
        let p = plain(4 * C);
        let at = |c: usize| (c * C + 3) as u64;
        for fails in [false, true] {
            let slow = Slow {
                data: envelope(&p, 9, 5, 11),
                fails,
                asked: Default::default(),
                go: Default::default(),
            };
            let e = open(slow, 11, u64::MAX).unwrap();
            let naps = || e.kept.as_ref().unwrap().naps.load(Ordering::Relaxed);
            let until = |what: &str, f: &dyn Fn() -> bool| {
                let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while !f() {
                    if std::time::Instant::now() > end {
                        // Both threads end before this one says so.
                        e.source().go.store(true, Ordering::Release);
                        panic!("never: {what}");
                    }
                    std::hint::spin_loop();
                }
            };
            std::thread::scope(|s| {
                let first = s.spawn(|| e.slice_at(at(1), 9).map(<[u8]>::to_vec));
                until("the fill at its source", &|| {
                    e.source().asked.load(Ordering::Acquire)
                });
                assert_eq!(naps(), 0, "nobody waits yet");
                let second = s.spawn(|| e.slice_at(at(1), 9).map(<[u8]>::to_vec));
                until("a wait that leaves the core", &|| naps() >= 3);
                e.source().go.store(true, Ordering::Release);
                let want = p[C + 3..C + 12].to_vec();
                assert_eq!(first.join().unwrap(), (!fails).then(|| want.clone()));
                assert_eq!(second.join().unwrap(), Some(want));
            });
            // The first chunk at the open and the second, once each.
            assert_eq!(e.aead.decrypts.load(Ordering::Relaxed), 2, "{fails}");
        }
    }

    /// The kept plaintext is in pages of the system's size, whatever the
    /// kernel would give anonymous memory in, and in no core file.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn kept_plaintext_is_in_small_pages_and_no_core_file() {
        let stored = envelope(&plain(1 << 20), 12, 5, 11);
        let e = Encrypted::open(SliceBytes(&stored), Toy::new(11)).unwrap();
        let at = e.kept.as_ref().unwrap().map.as_ptr() as usize;
        let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut inside = false;
        let flags = smaps.lines().find_map(|line| {
            let ends = line.split(' ').next().and_then(|r| r.split_once('-'));
            let hex = |s| usize::from_str_radix(s, 16).ok();
            if let Some((a, b)) = ends.and_then(|(a, b)| Some((hex(a)?, hex(b)?))) {
                inside = a <= at && at < b;
            }
            line.strip_prefix("VmFlags:").filter(|_| inside)
        });
        let flags: Vec<&str> = flags.expect("the mapping").split_whitespace().collect();
        assert!(flags.contains(&"nh") && flags.contains(&"dd"), "{flags:?}");
    }

    /// A long range lent once is known whole after, and asked for again it
    /// costs no look at its chunks: a section a reader borrows is asked for
    /// at every lookup.
    #[test]
    fn a_section_lent_once_is_not_walked_again() {
        let p = plain(100 * C);
        let stored = envelope(&p, 9, 5, 11);
        let e = open(SliceBytes(&stored), 11, u64::MAX).unwrap();
        let walked = |e: &Encrypted<SliceBytes, Toy>| {
            e.kept.as_ref().unwrap().walked.load(Ordering::Relaxed)
        };
        let lend = |a: usize, b: usize| {
            assert_eq!(e.slice_at(a as u64, b - a).unwrap(), &p[a..b], "{a}..{b}")
        };

        lend(10 * C, 40 * C);
        assert_eq!(walked(&e), 30, "thirty chunks, each looked at");
        for _ in 0..3 {
            lend(10 * C, 40 * C);
            lend(12 * C + 3, 30 * C - 9);
        }
        assert_eq!(walked(&e), 30, "known whole, and a part of it too");
        // A range that runs one chunk past what is known is walked, and is
        // what it should be: what is known is no more than what was looked
        // at.
        lend(32 * C, 41 * C);
        assert_eq!(walked(&e), 39);
        lend(32 * C, 48 * C);
        assert_eq!(walked(&e), 55);
        // A short range is walked each time and takes no place.
        let places = |e: &Encrypted<SliceBytes, Toy>| {
            let known = &e.kept.as_ref().unwrap().known;
            known
                .iter()
                .filter(|k| k.load(Ordering::Relaxed) != UNKNOWN)
                .count()
        };
        assert_eq!(places(&e), 3);
        for _ in 0..2 {
            lend(60 * C, 63 * C);
        }
        assert_eq!(walked(&e), 61);
        assert_eq!(places(&e), 3, "a short range remembered");
        // One more long range fills the places; a fifth, shorter than all
        // of them, puts none of them out, and each is still known.
        lend(64 * C, 77 * C);
        let filled = walked(&e);
        assert_eq!((filled, places(&e)), (61 + 13, 4));
        lend(90 * C, 98 * C);
        lend(90 * C, 98 * C);
        assert_eq!(walked(&e), filled + 16, "the shortest took no place");
        lend(10 * C, 40 * C);
        lend(32 * C, 41 * C);
        lend(32 * C, 48 * C);
        lend(64 * C, 77 * C);
        assert_eq!(walked(&e), filled + 16);
        // A longer one takes the shortest's place, and only that one.
        lend(78 * C, 90 * C);
        lend(78 * C, 90 * C);
        lend(10 * C, 40 * C);
        lend(32 * C, 48 * C);
        lend(64 * C, 77 * C);
        assert_eq!(walked(&e), filled + 16 + 12);
        lend(32 * C, 41 * C);
        assert_eq!(
            walked(&e),
            filled + 16 + 12,
            "inside a longer one still known"
        );
        // With every chunk kept, nothing is walked at all.
        lend(0, p.len());
        let all = walked(&e);
        assert_eq!(all, filled + 16 + 12 + 100, "the whole object, once");
        lend(60 * C, 63 * C);
        lend(1, p.len() - 1);
        lend(90 * C, 99 * C);
        assert_eq!(walked(&e), all);
    }

    /// `decrypt` writes what `encrypt` read, at every length around a
    /// chunk's and a write piece's, from a source that lends and one that
    /// copies, and answers the header.
    #[test]
    fn the_whole_object_decrypts_to_what_was_encrypted() {
        let lens = [0, 1, C - 1, C, C + 1, 5 * C, 5 * C + 7, 3000];
        for n in lens {
            let p = plain(n);
            let stored = envelope(&p, 9, 4, 11);
            let mut out = Vec::new();
            let hdr = decrypt(&SliceBytes(&stored), &mut out, &Toy::new(11)).unwrap();
            assert_eq!(out, p, "{n} bytes, lent");
            assert_eq!((hdr.plain_len(), hdr.key_id()), (n as u64, 9));
            let mut out = Vec::new();
            decrypt(&Copying::new(stored), &mut out, &Toy::new(11)).unwrap();
            assert_eq!(out, p, "{n} bytes, copied");
        }
        // Past a write piece, at the default chunk: the pieces written as
        // they fill and the tail after them, nothing twice and nothing lost.
        let p = plain(WRITE_PIECE * 2 + 4321);
        let stored = envelope(&p, DEFAULT_CHUNK_SHIFT, 5, 11);
        let mut out = Vec::new();
        decrypt(&SliceBytes(&stored), &mut out, &Toy::new(11)).unwrap();
        assert!(out == p, "past two write pieces");
    }

    /// A byte changed anywhere in the object, a wrong key, an object cut
    /// short: each refuses the whole of it, and what reached the output
    /// before the refusal is plaintext from before the damage and nothing
    /// else -- never a byte of the chunk that failed.
    #[test]
    fn a_whole_object_that_fails_a_check_gives_nothing_past_it() {
        let p = plain(4 * C + 100);
        let stored = envelope(&p, 9, 4, 11);
        for at in (0..stored.len()).step_by(3) {
            let mut bad = stored.clone();
            bad[at] ^= 0x40;
            let mut out = Vec::new();
            assert!(
                decrypt(&SliceBytes(&bad), &mut out, &Toy::new(11)).is_err(),
                "byte {at} changed"
            );
            assert!(p.starts_with(&out), "byte {at}: the output is a prefix");
            let chunk = at.saturating_sub(D) / S;
            assert!(out.len() <= chunk * C, "byte {at}: nothing of its chunk");
        }
        let mut out = Vec::new();
        assert!(decrypt(&SliceBytes(&stored), &mut out, &Toy::new(12)).is_err());
        assert!(out.is_empty(), "a wrong key gives nothing");
        let mut out = Vec::new();
        let cut = &stored[..stored.len() - 1];
        assert!(decrypt(&SliceBytes(cut), &mut out, &Toy::new(11)).is_err());
        assert!(
            out.is_empty(),
            "an object cut short is refused at its header"
        );
    }

    #[test]
    fn sha256_is_the_standards() {
        let hex = |b: [u8; 32]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        for (msg, want) in [
            (
                &b""[..],
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
        ] {
            assert_eq!(hex(sha256(msg)), want, "{:?}", String::from_utf8_lossy(msg));
        }
        // A message that fills a block to its last length byte, and one
        // past it: the padding takes a block of its own.
        let a = vec![b'a'; 1_000_000];
        assert_eq!(
            hex(sha256(&a)),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    /// SHA-256 taken in pieces is SHA-256 taken whole, for pieces that end
    /// on each side of a block's end and of the padding's.
    #[test]
    fn sha256_in_pieces_is_sha256_whole() {
        let data: Vec<u8> = (0..300u32).map(|i| (i * 7 + 3) as u8).collect();
        for len in [0, 1, 55, 56, 63, 64, 65, 119, 120, 128, 300] {
            let whole = sha256(&data[..len]);
            for cut in [0, 1, 31, 55, 56, 63, 64, 65] {
                let cut = cut.min(len);
                let mut s = Sha256::new();
                s.update(&data[..cut]);
                s.update(&data[cut..len]);
                assert_eq!(s.finish(), whole, "{len} bytes cut at {cut}");
            }
        }
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// HMAC-SHA-256 is RFC 4231's: its test cases 1 to 4, 6 and 7 (5 is of
    /// a tag cut short, which nothing here makes), a key past a block's
    /// length among them, and the message given in parts.
    #[test]
    fn hmac_sha256_is_rfc_4231s() {
        let long_key = [0xaau8; 131];
        let cases: [(&[u8], &[u8], &str); 6] = [
            (
                &[0x0b; 20],
                b"Hi There",
                "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
            ),
            (
                b"Jefe",
                b"what do ya want for nothing?",
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            ),
            (
                &[0xaa; 20],
                &[0xdd; 50],
                "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
            ),
            (
                &[
                    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22,
                    23, 24, 25,
                ],
                &[0xcd; 50],
                "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b",
            ),
            (
                &long_key,
                b"Test Using Larger Than Block-Size Key - Hash Key First",
                "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
            ),
            (
                &long_key,
                b"This is a test using a larger than block-size key and a larger than \
                  block-size data. The key needs to be hashed before being used by the HMAC \
                  algorithm.",
                "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
            ),
        ];
        for (i, (key, msg, want)) in cases.iter().enumerate() {
            let want = unhex(want);
            assert_eq!(hmac_sha256(key, &[msg]).to_vec(), want, "case {i}");
            let cut = msg.len() / 3;
            assert_eq!(
                hmac_sha256(key, &[&msg[..cut], &[], &msg[cut..]]).to_vec(),
                want,
                "case {i} in parts"
            );
        }
    }

    /// HKDF-SHA-256 is RFC 5869's: its test cases 1 to 3, an output of
    /// several blocks and an empty salt and information among them.
    #[test]
    fn hkdf_sha256_is_rfc_5869s() {
        let span = |a: u8, b: u8| (a..=b).collect::<Vec<u8>>();
        let cases = [
            (
                vec![0x0b; 22],
                span(0x00, 0x0c),
                span(0xf0, 0xf9),
                "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865",
            ),
            (
                span(0x00, 0x4f),
                span(0x60, 0xaf),
                span(0xb0, 0xff),
                "b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c\
                 59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71\
                 cc30c58179ec3e87c14c01d5c1f3434f1d87",
            ),
            (
                vec![0x0b; 22],
                Vec::new(),
                Vec::new(),
                "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8",
            ),
        ];
        for (i, (ikm, salt, info, want)) in cases.iter().enumerate() {
            let want: String = want.split_whitespace().collect();
            let want = unhex(&want);
            let mut out = vec![0u8; want.len()];
            hkdf_sha256(salt, ikm, info, &mut out);
            assert_eq!(out, want, "case {}", i + 1);
        }
    }

    /// A nonce is drawn from the whole id and a tag covers the header and
    /// the context; a header of any version but the one written is refused
    /// by its version, the one before this among them.
    #[test]
    fn a_nonce_is_drawn_from_the_whole_id_and_another_version_is_refused() {
        let mut id = [0u8; 16];
        id[15] = 1;
        let mut other = id;
        other[15] = 2;
        let hdr = |id| Header::new(5000, 9, id, 0).unwrap();
        assert_eq!(hdr(id).version(), VERSION);
        assert_ne!(
            hdr(id).nonce(0)[..8],
            hdr(other).nonce(0)[..8],
            "ids that differ past their eighth byte"
        );
        assert_eq!(hdr(id).nonce(0)[..8], sha256(&id)[..8]);
        assert_eq!(hdr(id).nonce(7)[8..], 7u32.to_le_bytes());
        let mut b = hdr(id).encode();
        assert_eq!(Header::parse(&b).unwrap(), hdr(id));
        assert_eq!(hdr(id).aad(&[]), b);
        let mut bound = b.to_vec();
        bound.extend_from_slice(b"which");
        assert_eq!(hdr(id).aad(b"which"), bound);
        for version in [0u32, 1, 3, u32::MAX] {
            b[8..12].copy_from_slice(&version.to_le_bytes());
            let e = Header::parse(&b).unwrap_err().to_string();
            let words = format!("of version {version}; this reader reads version 2");
            assert!(e.contains(&words), "{e}");
        }
    }

    /// Bound to a context, an envelope opens only under that context, by
    /// each of the readers, and a mutant that leaves the context out of
    /// the tag would open it under any.
    #[test]
    fn a_context_is_held_to_every_chunk() {
        let p = plain(3 * C + 7);
        let opts = EncryptOptions {
            chunk_shift: 9,
            key_id: 0,
        };
        let mut out = Vec::new();
        encrypt_with_id(
            &SliceBytes(&p),
            &mut out,
            &Toy::new(5),
            &opts,
            [4; 16],
            b"x-17",
        )
        .unwrap();
        for keep in KEEPS {
            let ro = ReadOptions { keep_bytes: keep };
            let e = Encrypted::open_for(VecBytes(out.clone()), Toy::new(5), b"x-17", &ro).unwrap();
            assert_eq!(read_whole(&e).unwrap(), p, "keep {keep}");
            for ctx in [&b""[..], b"x-18", b"x-17\0", b"x-1"] {
                assert!(
                    Encrypted::open_for(VecBytes(out.clone()), Toy::new(5), ctx, &ro).is_err(),
                    "opened under {ctx:?}, keep {keep}"
                );
            }
        }
        let mut whole = Vec::new();
        decrypt_for(&VecBytes(out.clone()), &mut whole, &Toy::new(5), b"x-17").unwrap();
        assert_eq!(whole, p);
        let mut none = Vec::new();
        assert!(decrypt_for(&VecBytes(out.clone()), &mut none, &Toy::new(5), b"x-71").is_err());
        assert!(none.is_empty(), "nothing of another object written out");
        assert!(decrypt(&VecBytes(out), &mut none, &Toy::new(5)).is_err());
    }

    /// A reader that keeps nothing remembers its last chunks on the
    /// thread, and where it drops they are zeroed and forgotten.
    #[test]
    fn a_dropped_reader_leaves_no_plaintext_remembered() {
        let p = plain(3 * C);
        let stored = envelope(&p, 9, 2, 4);
        let e = open(SliceBytes(&stored), 4, 0).unwrap();
        assert_eq!(read_whole(&e).unwrap(), p);
        let id = e.id;
        let held = |id| {
            SCRATCH.with(|s| {
                let memo = s.memo.take();
                let n = memo
                    .iter()
                    .filter(|m| m.of.is_some_and(|(of, _)| of == id) || !m.plain.is_empty())
                    .count();
                s.memo.set(memo);
                n
            })
        };
        assert!(held(id) > 0, "the control: the reader's chunks remembered");
        drop(e);
        assert_eq!(held(id), 0, "plaintext remembered past the reader");
    }

    /// An envelope whose header says more than the writer wrote, the
    /// source agreeing with it, is refused at its first chunk's tag, and
    /// nothing is sized by its length before: no kept plaintext is begun.
    #[test]
    fn a_header_is_held_to_its_tag_before_its_length_sizes_anything() {
        let p = plain(3 * C);
        /// A source of `len` bytes that holds `head` and zeroes after it,
        /// as a sparse file or a server's answer does.
        struct Sparse(Vec<u8>, u64);
        impl Bytes for Sparse {
            fn len(&self) -> u64 {
                self.1
            }
            fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<()> {
                for (i, b) in dst.iter_mut().enumerate() {
                    *b = usize::try_from(off + i as u64)
                        .ok()
                        .and_then(|at| self.0.get(at))
                        .copied()
                        .unwrap_or(0);
                }
                Ok(())
            }
        }
        let mut head = envelope(&p, 9, 2, 4);
        let forged = Header::new(1 << 40, 9, [2; 16], 9).unwrap();
        head[..Header::LEN].copy_from_slice(&forged.encode());
        let made = || KEPT_MADE.with(Cell::get);
        let before = made();
        let e = open(Sparse(head, forged.stored_len()), 4, u64::MAX)
            .err()
            .expect("a forged length opened");
        assert!(e.to_string().contains("failed its check"), "{e}");
        assert_eq!(made(), before, "a kept plaintext begun before the tag");
        // The control: an envelope that is what it says begins one.
        let good = envelope(&p, 9, 2, 4);
        assert!(open(VecBytes(good), 4, u64::MAX).is_ok());
        assert_eq!(made(), before + 1);
    }
}
