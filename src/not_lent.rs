//! What the read path does not hand out, as doctests: each call that must
//! not compile outside the crate, beside the call a caller makes instead.
//!
//! A reader asks its byte source for the bytes it is about to read
//! (`Bytes::slice_at`, `Bytes::read_at`), which every kind of source
//! answers. The read path's own borrows of a section whole -- a section
//! lent on the bounds check alone, which a source that lends by the piece
//! refuses, and the record regions as slices -- and the address behind a
//! paged mapping are not reachable from outside the crate. The examples
//! that do not compile come in groups, and each group is followed, or
//! preceded where it continues the one before, by an example that does:
//! the call a caller outside the crate makes instead.
//!
//! A mapping is not lent as it lies by a call of its own:
//!
//! ```compile_fail
//! fn whole(p: &std::path::Path) -> std::io::Result<usize> {
//!     // SAFETY: nothing changes the file while it is mapped.
//!     Ok(unsafe { supdb::MmapBytes::open(p) }?.as_slice().len())
//! }
//! ```
//! ```compile_fail
//! fn whole(p: &std::path::Path) -> std::io::Result<usize> {
//!     // SAFETY: nothing changes the file while it is mapped.
//!     Ok(unsafe { supdb::MmapBytes::open(p) }?.lend_whole_map().len())
//! }
//! ```
//! ```no_run
//! fn whole(p: &std::path::Path) -> std::io::Result<usize> {
//!     // SAFETY: nothing changes the file while it is mapped.
//!     Ok(supdb::Bytes::len(&unsafe { supdb::MmapBytes::open(p) }?) as usize)
//! }
//! ```
//!
//! A section lent on the bounds check alone, which answers nothing for a
//! source that lends by the piece, is the read path's own; it is not called
//! from outside the crate, and a caller asks instead:
//!
//! ```compile_fail
//! fn section<B: supdb::Bytes>(b: &B) -> Option<&[u8]> {
//!     b.lend_at(0, 1)
//! }
//! ```
//! ```no_run
//! fn section<B: supdb::Bytes>(b: &B) -> Option<&[u8]> {
//!     b.slice_at(0, 1)
//! }
//! ```
//!
//! nor with the token it takes, which only the read path makes, whether it
//! is named or inferred (a call whose argument diverges compiles, and never
//! reaches the method; one made in unsafe code is outside what a type can
//! refuse):
//!
//! ```compile_fail
//! fn section<B: supdb::Bytes>(b: &B) -> Option<&[u8]> {
//!     b.lend_at(0, 1, supdb::blob::lend_seal::Token::new())
//! }
//! ```
//! ```compile_fail
//! fn section<B: supdb::Bytes>(b: &B) -> Option<&[u8]> {
//!     b.lend_at(0, 1, Default::default())
//! }
//! ```
//!
//! and a source outside the crate keeps the default lend, since it cannot
//! write the method's signature:
//!
//! ```compile_fail
//! struct Mine(Vec<u8>);
//! impl supdb::Bytes for Mine {
//!     fn len(&self) -> u64 {
//!         self.0.len() as u64
//!     }
//!     fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
//!         dst.copy_from_slice(&self.0[off as usize..off as usize + dst.len()]);
//!         Ok(())
//!     }
//!     fn lend_at(&self, off: u64, len: usize, _: supdb::blob::lend_seal::Token) -> Option<&[u8]> {
//!         self.0.get(off as usize..off as usize + len)
//!     }
//! }
//! ```
//! ```compile_fail
//! struct Mine(Vec<u8>);
//! impl supdb::Bytes for Mine {
//!     fn len(&self) -> u64 {
//!         self.0.len() as u64
//!     }
//!     fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
//!         dst.copy_from_slice(&self.0[off as usize..off as usize + dst.len()]);
//!         Ok(())
//!     }
//!     fn lend_at(&self, off: u64, len: usize) -> Option<&[u8]> {
//!         self.0.get(off as usize..off as usize + len)
//!     }
//! }
//! ```
//! ```
//! struct Mine(Vec<u8>);
//! impl supdb::Bytes for Mine {
//!     fn len(&self) -> u64 {
//!         self.0.len() as u64
//!     }
//!     fn read_at(&self, off: u64, dst: &mut [u8]) -> std::io::Result<()> {
//!         dst.copy_from_slice(&self.0[off as usize..off as usize + dst.len()]);
//!         Ok(())
//!     }
//!     fn slice_at(&self, off: u64, len: usize) -> Option<&[u8]> {
//!         self.0.get(off as usize..off as usize + len)
//!     }
//! }
//! ```
//!
//! The writer's own handle is lent for reading and is not handed out to
//! change: a `Db` whose handle could be taken from it and another's put in
//! its place would write into that one's table.
//!
//! ```compile_fail
//! fn swapped(db: &mut supdb::Db, other: &mut supdb::Reader) {
//!     std::mem::swap(&mut **db, other);
//! }
//! ```
//! ```
//! fn read(db: &supdb::Db) -> &supdb::Reader {
//!     db
//! }
//! ```
//!
//! What stands behind a paged mapping is the engine's to implement:
//!
//! ```compile_fail
//! fn named<T: supdb::bytes::Paging>(_: &T) {}
//! ```
//! ```
//! fn named<T: supdb::bytes::Bytes>(_: &T) {}
//! ```
//!
//! A segment's record regions are not handed out as slices; where they lie
//! is:
//!
//! ```compile_fail
//! fn regions(b: &supdb::Blob<supdb::MmapBytes>) -> usize {
//!     b.record_regions().map_or(0, |(r, _)| r.len())
//! }
//! ```
//! ```compile_fail
//! fn regions(b: &supdb::Blob<supdb::MmapBytes>) -> usize {
//!     usize::from(b.record_pieces().is_some())
//! }
//! ```
//! ```
//! fn regions(b: &supdb::Blob<supdb::MmapBytes>) -> usize {
//!     b.record_region_place().map_or(0, |(_, n)| n)
//! }
//! ```
//!
//! An ordered index is not opened by a path from outside the crate, since
//! its file is mapped on the store's word that nothing writes it meanwhile;
//! a caller opens the store, or maps a file on a word of its own:
//!
//! ```compile_fail
//! fn index(p: &std::path::Path) -> bool {
//!     supdb::ordindex::OrdIndex::open(p, 1).is_ok()
//! }
//! ```
//! ```compile_fail
//! fn index(p: &std::path::Path) -> bool {
//!     supdb::ordindex::OrdIndex::open_bound(p, 1, 0).is_ok()
//! }
//! ```
//! ```no_run
//! fn mapped(p: &std::path::Path) -> bool {
//!     // SAFETY: nothing changes the file while it is mapped.
//!     unsafe { supdb::MmapBytes::open(p) }.is_ok()
//! }
//! ```

/// The Rust of the browser reader's README, which compiles.
#[doc = include_str!("../web/README.md")]
mod web_readme {}

/// The usage guide's examples. Each is a function of what it is handed and
/// is compiled and not run: they write `./store` and `./day.sup`, names of
/// the reader's own directory.
#[doc = include_str!("../docs/rust.md")]
mod rust_guide {}

/// The encryption guide's, the same.
#[cfg(all(feature = "cipher", target_os = "linux"))]
#[doc = include_str!("../docs/encryption.md")]
mod keys_guide {}
