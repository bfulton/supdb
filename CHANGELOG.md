# Changelog

What a caller of the crate meets, by release. The store format is versioned
apart from the crate (`supdb::STORE_FORMAT`): a release opens every store
from `STORE_FORMAT_OLDEST` to its own, brings an older one up to its own at
the open, and refuses a newer one by its version.

## Unreleased

### Store format

- Version 4, and 5 for a store kept in one file. A store v0.1.0 wrote opens;
  v0.1.0 refuses a store this one has written to. Hashes are keyed by a seed
  each store draws, so no input can be made to collide in every store.

### Added

- `Reader::scan_range` and `Reader::scan_prefix`: a scan to an end key, and
  over the keys that share a prefix.
- `Reader::cursor`: a position in the store that outlives a call.
- `Db::stats` and `Reader::stats`: the store's counts as documented structs.
- `Options::key_check`: a segment's keys checked against their checksums at
  the open, at the first read of each piece, or never.
- `Db::cipher_mark`: a mark a caller keeps outside a store under a cipher,
  by which its next open refuses an older copy of it.

### Changed

- Every fallible call answers `supdb::Error`, whose `ErrorKind` tells damage
  from misuse, a refused store and a failure of the system's.
- `Db::create` and `Db::open` remove nothing they did not make: a directory
  that is not a store is refused and left as found.
- A `put` of a key above every key in the store is written as an append is,
  once, to the file it stays in.
- An `open` checks a store's segments on every core.
- An `open` of a store that was killed reads its log where it lies, on every
  core, and copies none of it, past a few hundred kilobytes. It returns once
  every record is checked, and the store's thread writes them out as segments
  behind it.
- Under `SyncPolicy::Always` a store drops its log from the page cache only
  where its files come to more than a quarter of the memory it may use, so
  that an `open` after the process was killed finds the log there.
- What a crash left that nothing names is removed behind an `open`, by the
  store's thread, and so is the sync of the manifest it read. If that sync
  fails, the store's next commit, `sync`, `flush` or `settle` answers it.
- A store under a cipher is behind the `cipher` feature, and the tests' seams
  behind `testing`. Neither is on by default.

### Fixed

- A key whose inline value is longer than 16 MiB, with `Options::inline_bytes`
  raised that far, reads back from a store opened under
  `KeyCheck::AtFirstRead`, where it read as absent.
- A scan under `Isolation::Dirty` could answer without writes made around the
  end of a seal, until the store's next commit.
- A power cut during the `open` of a store that was killed while appending
  keys in order could leave keys reading as they had before they were
  replaced or deleted, where those writes had not reached a segment yet.

## 0.1.0 (2026-12-03)

The first tagged release: the engine, the browser reader and the benchmark
suite.
