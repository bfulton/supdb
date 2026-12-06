//! The on-disk format's fixed quantities.
//!
//! These are properties of a supdb file, not of whatever wrote it. They live
//! apart from any writer because two of them exist -- a segment writer and,
//! historically, a store -- and three readers parse what either produced.
//! `blob.rs` keeps its own copies and asserts they match these, which is why
//! a drift between a writer and a reader has never shipped.

/// The superblock magic, and the version gate.
///
/// Every scalar in a supdb file goes to disk little-endian, but the two
/// structures that make the format fast are addressed in place regardless:
/// `flatindex` hands back `&[Ext]` borrowed out of the mapping, and a block
/// table's records are reinterpreted rather than decoded. So a file is
/// self-consistent only on the byte order that wrote it.
///
/// Two things refuse, in different directions, and it is worth naming both
/// because each looks incomplete alone. The magic goes to disk `to_ne_bytes`
/// while `Blob` reads it back `from_le_bytes`, and that asymmetry is the
/// byte-order mark: a file written big-endian reads back byte-swapped on a
/// little-endian machine and fails the comparison. The other direction never
/// reaches the comparison, because `Blob::open` refuses a big-endian target
/// outright -- the index is addressed in place, so a big-endian reader would
/// misread a valid little-endian file rather than reject it.
///
/// The low bytes are the format version, and a reader from before a version
/// refuses a file rather than misreading it. 0004 when redo-log frames grew a
/// kind byte; 0005 when an extent's byte length became a count and the top bit
/// became the tombstone flag, which also brought inline runs; 0006 when bit 30
/// of that word became `FIXED` and a run of one width lost its per-value
/// length prefixes; 0007 when a record holding one inline run became compact,
/// a four-byte header in place of its extent, flagged by the top bit of the
/// extent count -- which an older reader would take for 32,768 extents;
/// 0008 when the key index's hash was keyed by a seed its header carries
/// (`flatindex::Seed`), which an older reader would take for FNV-1a's slots
/// and find no key in.
///
/// A file of 0007 is still read, its index by FNV-1a (`MAGIC_FNV`).
pub(crate) const MAGIC: u64 = 0x5355_5044_4200_0008;

/// The magic before the key index's hash was keyed: a file of it is read,
/// and its key index is of the version that hashes by FNV-1a.
pub(crate) const MAGIC_FNV: u64 = 0x5355_5044_4200_0007;

/// The records' layout, which a derived file that copies records verbatim
/// names (`db::zpages`): that of 0007, which 0008 did not change, so a
/// form file of a segment of either attaches to the other's records.
pub(crate) const REC_MAGIC: u64 = MAGIC_FNV;

/// The superblock page: two slots in the first sector-pair of the file, which
/// a writer alternates between.
///
/// Alternating slots make publishing a new state atomic in the way that
/// matters -- a torn write can damage at most the slot being written, and the
/// other still describes a complete, older state. Recovery picks the valid
/// slot with the higher generation.
pub(crate) const SUPER: u64 = 4096;

/// The stride between the two superblock slots.
pub(crate) const SLOT: u64 = 512;

/// Encoded size of a superblock: the fields, then the magic, then the
/// checksum.
///
/// Named because eight call sites used to slice the literal, and adding two
/// fields left every one of them reading a prefix that no longer contained
/// the checksum -- a format change that presented itself as "no valid supdb
/// checkpoint" on a healthy file.
pub(crate) const SUPER_BYTES: usize = 144;

/// The superblock field that holds the file's flags: field 9, which the
/// segment writer wrote zero from the start and no reader read.
///
/// A flag is a fact about the file a reader needs to read it as written,
/// so it is the file's and not an option a reader is opened with. A reader
/// refuses a bit it does not know rather than read past it: the field is
/// under the superblock's FNV, so a set bit is a writer's, and a writer
/// that sets a bit this reader cannot honour wrote a file it would misread.
/// A bit is added without moving the magic only when a reader from before
/// it errors on such a file rather than misreading it, as one does on
/// `SB_NO_BLOCK_SUMS` (its blocks fail their checksums).
pub(crate) const SB_FLAGS: usize = 9;

/// The file's blocks carry no checksums: every block and chunk checksum is
/// zero by design (`SegmentOptions::checksums` off where it was written).
/// A reader cannot tell those zeroes from damage, so it skips the block
/// checks for such a file and verifies everything else as before.
///
/// A file written with checksums off before the flag existed carries the
/// zeroes and no flag: field 9 zero, it reads as a file with checksums,
/// and with a reader's block checks on its blocks fail them. Such a file
/// is read with `BlobOptions::verify_checksums` off.
pub(crate) const SB_NO_BLOCK_SUMS: u64 = 1;

/// Every flag this build knows.
pub(crate) const SB_KNOWN_FLAGS: u64 = SB_NO_BLOCK_SUMS;
