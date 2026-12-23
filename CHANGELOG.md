# Changelog

What a caller of the crate meets, by release. The store format is versioned
apart from the crate (`supdb::STORE_FORMAT`): a release opens every store
from `STORE_FORMAT_OLDEST` to its own, brings an older one up to its own at
the open, and refuses a newer one by its version.

## Unreleased

### Store format

- Version 4. A store v0.1.0 wrote opens,
  and from that open on v0.1.0 refuses it, whether or not anything was written:
  try this release on a copy. Do not call v0.1.0's `Db::create` on a store's
  directory, which it does not refuse and writes over.
- Hashes are keyed by a seed each store draws, so no input can be made to
  collide in every store.

### Added

- `Reader::scan_range` and `Reader::scan_prefix`: a scan to an end key, and
  over the keys that share a prefix.
- `Reader::cursor`: a position in the store that outlives a call.
- `Db::stats` and `Reader::stats`: the store's counts as documented structs.
- `Options::key_check`: a segment's keys checked against their checksums at
  the open, at the first read of each piece, or never.
- `Db::cipher_mark`: a mark a caller keeps outside a store under a cipher,
  by which its next open refuses an older copy of it.
- `Db::rollback`: drops what is staged.
- `Txn::put`: replaces a key's values, as `Db::put` does.
- `Options::memory_budget`: the memory the store may take, stated by the
  caller.

### Changed

- A `commit` that answers `Err` leaves nothing staged. 0.1.0 kept the batch of
  a refused log write, or of a commit that answered an earlier failure, for the
  next `commit`. A caller that retried by calling `commit` again stages the
  batch again first, or it commits an empty batch and is answered `Ok`.
- A transaction refused because a key or a value is too long also drops what was
  staged before `begin`, as any commit that fails does.
- Every fallible call answers `supdb::Error`, whose `ErrorKind` tells damage
  from misuse, a refused store and a failure of the system's. A mistake in a
  call to a `SegmentWriter` is `ErrorKind::Refused`.
- `SegmentWriter::finish` refuses a segment that is not what its caller wrote:
  after a write or a sync that failed, after a value given with no key open, and
  where the inline limit, the head reserve or the marking changed after the
  first key. `sync` and `mark` refuse one after a write that failed inside a
  marked batch, where the call made again answered `Ok` over a batch written
  twice.
- `SyncPolicy::EveryN(0)` is refused at the create and the open. 0.1.0 took it
  as `EveryN(1)`.
- `Db::create` and `Db::open` remove nothing they did not make: a directory
  that is not a store is refused and left as found.
- A `put` of a key above every key in the store is written as an append is,
  once, to the file it stays in, where its value is at most
  `Options::inline_bytes` and the store is in the clear.
- An `open` of a large store checks its segments on several cores.
- A `Db` lends its `Reader` to read through and not to change: it no longer
  implements `DerefMut`.
- A store under a cipher is behind the `cipher` feature, and the tests' seams
  behind `testing`. Neither is on by default.
- A thread the system refuses is an error, or work done without it, and never a
  panic. A panic of a store's own thread is raised once every thread of the
  store has ended.
- A merge or a promotion that fails leaves no file behind and is tried again,
  and a damaged segment keeps only its own range from being merged. On a
  filesystem without hard links a range is merged where it would have been
  promoted.
- A block that cannot be read fails the scan that reads it, and no commit.
- `lz4_flex` is asked for without its `frame` feature, so a dependent builds
  one crate fewer.

### Removed or renamed

- `Options::verify_at_open`: use `Options::key_check`.
- `BackgroundIo::Idle` is `BackgroundIo::Low`.
- `MmapBytes::open` is `unsafe`: its caller promises that nothing cuts or writes
  the file while it is mapped.
- `Blob::block_extents`, `Blob::block_table_bytes`,
  `blob::sparse_open_ranges_via`, `blob::sparse_fence_ranges_via` and
  `Reader::form_choices` are gone.

### Fixed

- A key whose inline value is longer than 16 MiB, with `Options::inline_bytes`
  raised that far, reads back from a store opened under
  `KeyCheck::AtFirstRead`, where it read as absent.
- A batch of more than one memtable addresses is refused at its `commit`, where
  it panicked. One whose keys pass what a segment's key section holds is sealed
  in several segments, where the store acknowledged it and then sealed nothing
  more.
- A scan or a seal over 4 GiB of unsealed keys answers an error, where it
  panicked.
- A `flush` whose keys fall in many partitions holds a bounded number of files
  open. It held two or more for each, so a store of some five hundred
  partitions could fail with too many open files.
- A scan made inside another scan's callback, through the same handle, no longer
  panics in a store larger than memory.

## 0.1.0 (2026-12-03)

The first tagged release: the engine, the browser reader and the benchmark
suite.
