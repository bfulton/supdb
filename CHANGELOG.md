# Changelog

What a caller of the crate meets, by release. The store format is versioned
apart from the crate (`supdb::STORE_FORMAT`): a release opens every store
from `STORE_FORMAT_OLDEST` to its own, brings an older one up to its own at
the open, and refuses a newer one by its version.

## 0.2.0 (2026-12-29)

### Store format

- Version 4. A store v0.1.0 wrote opens, and from that open on v0.1.0 refuses
  it, whether or not anything was written: try this release on a copy. Do not
  call v0.1.0's `Db::create` on a store's directory, which it does not refuse
  and writes over.
- Hashes are keyed by a seed each store draws, so no input can be made to
  collide in every store.

### Added

- `SyncPolicy::Unlogged`: no log is kept, so no commit pays for one, and a `sync`
  costs a `flush`. A process that is killed loses what it committed since.
- `Atomicity` and `Options::atomicity`: `Batch`, the default, shows and keeps a
  commit's writes together. `Write`, which `Unlogged` alone takes, shows each
  write by itself as its call returns, and takes writes from handles on any
  thread (`Db::writer`).
- `Options::shared_table_bytes` and `Options::shared_index_slots`: under
  `Atomicity::Write`, how much the table those writes go to holds before it is
  written out, and how large its index is made.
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
- `crypt::KeyWrap`: `StoreCipher::new` takes a master key held elsewhere, by a
  service that wraps and unwraps the store's own.
- `cipher_store_id`: the id of a store under a cipher, read without its key.
- `SegmentOptions::seed`: the seed a segment's hashes are keyed by.
- `Blob::key_hash`: how a file hashes a key, under its own seed.
- Browser: the worker's `open` takes `integrity`, a Subresource Integrity string
  its module must hash to.

### Changed

- A `commit` that answers `Err` leaves nothing staged. 0.1.0 kept the batch of
  a refused log write, or of a commit that answered an earlier failure, for the
  next `commit`. A caller that retried by calling `commit` again stages the
  batch again first, or it commits an empty batch and is answered `Ok`.
- A transaction refused because a key or a value is too long also drops what was
  staged before `begin`, as any commit that fails does.
- Every call of a store answers `supdb::Error`, whose `ErrorKind` tells damage
  from misuse, a refused store and a failure of the system's. A mistake in a
  call to a `SegmentWriter` is `ErrorKind::Refused`.
- An error the system answered says what the store was doing and to which file,
  and one a read met in a segment names the segment.
- The calls that take a path take anything that is `AsRef<Path>`.
- `SegmentWriter::finish` refuses a segment that is not what its caller wrote:
  after a write or a sync that failed, after a value given with no key open, and
  where the inline limit, the head reserve or the marking changed after the
  first key. `sync` and `mark` refuse one after a write that failed inside a
  marked batch, where the call made again answered `Ok` over a batch written
  twice.
- `SegmentWriter::mark` refuses a marker behind a key that has not exactly one
  inline value, or in a file with a head reserve: the recovery could not answer
  those.
- `Db::open` refuses a store whose two manifest files are gone, and leaves it as
  found. 0.1.0's opened one with the commits its log held.
- A store under a cipher is refused at `create` and `open` where the kernel does
  not take back the pages of a memory file (`madvise` with `MADV_REMOVE`), as a
  sandbox may not. 0.1.0 opened there, and its cache then grew past its budget.
- `Db::create` and `Db::open` refuse an option out of its bounds, by its name and
  with `ErrorKind::Unsupported`, before they touch the store. 0.1.0 took
  `inline_bytes` over 1,073,741,823, `partition_bytes` under 1 KiB,
  `segment.block_size` over 1 GiB, `segment.write_piece` under 4 KiB or over
  64 MiB, and `SyncPolicy::EveryN(0)`, which it read as `EveryN(1)`.
- `Db::create` and `Db::open` remove nothing they did not make: a directory
  that is not a store is refused and left as found.
- A symbolic link, a pipe or a device under the name of a store's file is
  refused, as `ErrorKind::Damaged`. 0.1.0 followed a link.
- An open after the process that wrote the store was killed first has the device
  take what that process left of its log, and reads it back from there. It takes
  longer by that.
- A `put` of a key above every key in the store is written as an append is,
  once, to the file it stays in, where its value is at most
  `Options::inline_bytes` and the store is in the clear.
- Under `SyncPolicy::Explicit`, on a machine of more than one processor, keys
  appended in order wait in the process for a write of 2 MiB that another thread
  makes, as other commits under it wait for a `sync`. A process killed before one
  loses the last of them, whole commits from the end and at most
  `Options::wal_hold_bytes`; 0.1.0's lost none that had been written in order.
  Such loads are faster, and so are point reads of the file they go to.
- A store that many point reads were made in gives the block cache of its scans
  its room back once the writes after those reads outnumber them. 0.1.0 waited for
  two stores' worth of writes. Without a sync at each commit, writing a store of
  millions of keys over after as many point reads is faster by it, and the first
  scans after that are slower. Where a memory limit leaves no room for both the
  records and the scans' copies of them, the rewrite and the scans after it are
  faster, and point reads after those scans are slower until the records are read
  back from disk. Either way the whole takes less time than it did.
- In a store of some ten thousand keys a read of a key it does not hold takes
  longer, by some fifteen nanoseconds. In larger stores it takes less time than it
  did, or as much.
- `settle` also merges what a delete made due and makes again work that was put
  off, so it may take longer, and it answers `Err` where one of them cannot be
  done. `commit` no longer answers a merge or a promotion that only wanted room:
  `Stats::merges_put_off` and `Stats::merge_put_off_for` say so. An open begins
  what is due by deletes a second after it.
- Small and empty partitions that lie side by side are made one, so a store
  flushed in small batches, or emptied, keeps few files. Ranges are also merged
  by their deletes, with no `flush` asked for.
- A partition of large values is cut by its bytes, near
  `Options::partition_bytes`.
- A read beside a load in random order asks only the unmerged segments that reach
  its key's partition. One such segment cut at bounds a merge had since moved made
  every read ask, and every scan walk, all of the store's.
- A `flush` of a store of files on Linux no longer waits for the ordered indexes of
  the segments it wrote. They stand in memory, 16 MiB at most, and are written a
  moment later. A store killed before that makes them again at its next open.
- An `open` of a large store checks its segments on several cores.
- A store under a cipher writes only as many merge outputs and form files at
  once as an eighth of its memory limit holds, and at least one. A form file's
  build gives way to a merge.
- A `Db` lends its `Reader` to read through and not to change: it no longer
  implements `DerefMut`.
- A store under a cipher is behind the `cipher` feature, and the tests' seams
  behind `testing`. Neither is on by default.
- `StoreCipher::cache_bytes` counts whole pages of memory. A store read at
  far-apart keys held up to about half as much again as the size stated; to
  keep what it held, state that much.
- A thread the system refuses is an error, or work done without it, and never a
  panic. A panic of a store's own thread is raised once every thread of the
  store has ended.
- A merge or a promotion that fails leaves no file behind and is tried again,
  and a damaged segment keeps only its own range from being merged. On a
  filesystem without hard links a range is merged where it would have been
  promoted.
- A block that cannot be read fails the scan that reads it, and no commit.
- A panic of the caller's `Aead` or `KeyWrap` is an error of the store's call,
  with the panic's words. One in `decrypt` closes the store to use until it is
  opened again, as a tag that does not match does. 0.1.0 let it unwind.
- A cursor answers a store's damage at the page that met it, where it handed
  the page over.
- An open refuses a store where a segment's last key does not read, under every
  `KeyCheck`; the option says so.
- An open whose logs hold more than one memtable addresses replays them into
  several, where it was refused.
- A store past about 11 GiB of data with large values seals more often: the
  memtable threshold that grows with a store is held to 1 GiB, a quarter of what
  a segment's key section addresses.
- A store opens, seals and reopens on a filesystem without hard links. A creation
  where a call the store needs is refused names the call and leaves no store.
- A store in a child its process forked refuses `commit`, `sync`, `flush`, `seal`,
  `settle` and `close`, and its drop writes nothing and waits for no lock another
  of the parent's threads held.
- `Reader::rmw` calls its closure once the put is made, with nothing held: the
  closure may read and write the store through any handle and ask the writer for
  a commit, a flush or a close. A closure that panics leaves the put standing,
  where it left the key unwritten, and a read of the key inside the closure sees
  the new value, where it saw the old.
- `Db::checkpoint` to a place another checkpoint is being made at answers
  `ErrorKind::Locked`.
- `count` of a key with many values not yet sealed no longer walks them: its time
  does not follow their number.
- `put_if` and `delete_if` read the key's newest value alone, so a condition on a
  key with many values costs what one on a key with few does.
- `count_fixed` and `scan_counts_fixed` answer only a count the key's records
  state.
- `read_all`, `count`, `count_hashed`, `intersect_fixed`, `scan_counts`,
  `scan_counts_fixed`, `ranges_for` and `ranges_for_many` answer damage where a
  key's record does not read. A plan that would name bytes past the object is
  damage, and a compressed block's table entry is checked before the block is
  decoded.
- `ReadOptions::keep_bytes` bounds the memory a reader's kept plaintext takes, by
  the page, and a range that does not fit is not kept.
- A program that depends on the crate no longer builds a shared library beside
  it.
- What a store takes for its tables and caches is sized by the memory limit less
  what else the process holds, and follows a limit that moves while the store
  runs. The machine's memory is read on macOS too.
- Compressed blocks are decoded with no unsafe code.
- Browser: 0.1.0's module does not read a segment this release writes. Deploy the
  new `supdb.wasm` before publishing one. A segment of a version the module does
  not know is `Unsupported`, where it was `Damaged`.
- Browser: `fetchIntoOpfs` keeps an object as `<escaped name>.object`, where 0.1.0
  kept it under `name`. The old file is left for the page to remove, and the
  browser's cache starts afresh.
- Browser: a cache throws `SupdbCacheStale` for an object replaced by one of
  another length or another `ETag`; `versions: false` leaves the `ETag` out.
- Browser: `generation` is the whole number, and an error past 2^53. The module's
  `supdb_generation` returns a `u64`.
- Browser: an answer or an object the module has no memory for is an `Io` error,
  and its readers stay open. Errors keep their name, message and kind through the
  worker, and arguments out of range are refused.
- `lz4_flex` is asked for without its `frame` feature, so a dependent builds
  one crate fewer.
- An open makes the commits it replays durable before it returns, under every
  sync policy. An open after a killed buffered store takes longer by that write.
- The first open of a store 0.1.0 wrote makes every ordered index again, about 8
  bytes a key, and goes on without one where the disk has no room.
- That open also checks every key index before it writes, and after a kill reads
  whole each segment whose records it is about to drop another copy of. One that
  is damaged refuses the open, with every file as it was.
- A store in the clear holds a `flock` on its directory beside its `LOCK`. Where
  another program holds an exclusive one there, as `flock DIR program` does, an
  open waits up to three seconds for it and is then refused; beside a shared one
  the store opens.
- The engine no longer compiles for a target that is 32-bit or big-endian. The
  browser's module is not touched by this.
- `Blob::read_all_hashed`, `read_all_fixed_hashed` and `count_hashed`, and
  `FlatIndex::with_lookup_hashed`, `read_fixed_hashed` and `lookup_full_hashed`,
  take the key's hash as a `flatindex::IndexHash`, which `blob.key_hash()` gives:
  `blob.key_hash().map(|h| h.hash(key))`. A segment written now is hashed under a
  seed of its own, so the number `flatindex::key_hash` gives finds none of its
  keys; passing one no longer compiles.
- A scan that starts among keys deleted since the last seal, beside sealed ones,
  goes over them in ever wider steps. A scan for one key began again at each of
  them in 0.1.0. What it takes still grows with their count.

### Removed or renamed

- `Options::verify_at_open`: use `Options::key_check`.
- `BackgroundIo::Idle` is `BackgroundIo::Low`.
- `MmapBytes::open` is `unsafe`: its caller promises that nothing cuts or writes
  the file while it is mapped.
- `Blob::block_extents`, `Blob::block_table_bytes`,
  `blob::sparse_open_ranges_via`, `blob::sparse_fence_ranges_via` and
  `Reader::form_choices` are gone.
- `ordindex::OrdIndex::open` is no longer public: open a store, or map a file with
  `MmapBytes::open`.
- `Blob::lookup_hashed` is gone: call `Blob::lookup` or `Blob::with_lookup`.
- `ordindex::Builder::finish_from`, `OrdIndex::seek_in`, `OrdIndex::top_key_at`
  and `OrdIndex::heads_all_resident` are no longer public: call
  `Builder::finish` and `OrdIndex::seek`. `Composer::new` and `Composer::finish`
  are the crate's own too: build an index with `Builder`.
- `FlatIndex::decode_record`, `rank_for`, `dir_entries`, `dir_slot_of`,
  `spare_dir`, `slot_for_insert`, `slot_value` and `set_bump`,
  `FenceView::region_len`, `flatindex::is_block_section` and
  `flatindex::decode_blocks` are no longer public: read a key section through
  `Blob`, or by `FlatIndex::lookup` and `FlatIndex::with_lookup`.
- Counters no program needs are no longer public: `Db::block_pool_misses`,
  `block_pool_on`, `forms_position`, `live_shared`, `mapped_resident_bytes`,
  `ord_rebuilt`, `phase_ns`, `run_remaps`, `same_blocks_asked`, `sharing`,
  `snapshot_lean_builds`, `stream_recycled`, `sweep_walks` and `wal_durable`, and
  `Reader::advice_random`, `block_state` and `ords_advised`. Others that the
  benchmark suite reads are off the docs' page. `Db::stats` and `Reader::stats`
  have the counts a program reads. The types of those counts, `db::zselect`,
  `STORE_FORMAT_ONE` and `MERGE_AHEAD_WINDOW` are off the page as well.
- `flatindex` takes the seed a file is hashed under, and its calls for a section
  with room to grow are gone.

### Fixed

- A power cut can keep the name of a log file and lose the one before it, where
  no sync had covered either. The store opened, and once the file before the
  gap was retired no open took it again, though every record was there. Each
  open now takes it.
- An open after a power cut that kept the later of the two names a run of ordered
  ingest had, and lost the first, takes the run by it, where it refused the store.
  So under `SyncPolicy::EveryN` and `Explicit`, where no sync had covered either.
- An open passes over a log file that a power cut left empty, where it refused
  the store.
- A container's memory limit is found where the container sees its group at
  another path than the machine does. The store took the machine's memory for it.
- A store with default options that is written over in random order beside scans
  no longer outgrows a container of about three times what its records take. The
  kernel often killed it there.
- A read made while its thread ends answers, where it ended the process.
- An error at the limit of open files or of memory mappings names the limit and
  what raises it.
- A thread the system does not start is an error that names the thread and the
  limits there are. Where a process had almost no memory mappings left, a create
  or an open could end it as the thread began; the thread is refused instead.
- A scan through a reader handle beside a writer sees every committed key and its
  newest values. Under the default options it could leave keys out, or hand over
  the values they replaced, with no error; point reads were right.
- A read, a scan or a count of a key that another handle writes meanwhile answers
  one state the key had. It could answer a put's value beside the older ones the
  put replaced, and two `Reader::rmw` calls could be given the same value.
- A store opened by a relative path stays in its directory when the process changes
  its own. Its later files, and commits answered `Ok`, went into whatever the same
  path meant there.
- A scan over neighbouring keys whose values pass 4 GiB hands over each key's own. It
  could lose some, hand over another key's, or panic.
- A `sync` under `SyncPolicy::EveryN` or `Explicit` answers a failure that only the
  store's own thread was told of. It could answer `Ok` over commits of an ordered
  load that the device had lost.
- Commits of an ordered load that no sync has covered are read from memory. Under
  `EveryN` and `Explicit`, one the device had refused could read as zeroes.
- A `flush` that fails leaves `SyncPolicy::EveryN(n)`'s count of unsynced commits as
  it stood. It began the count anew, so a power cut could take nearly twice `n`.
- A committed empty value may stand anywhere in the live table. At the end of one of
  its 4 MiB blocks, a read, a scan and the seal panicked.
- A store whose log file a power cut left short of its first page's header takes
  commits again. The first commit after the open panicked.
- An open after a power cut that lost only commits no sync had covered is not
  refused where a crash came as the store took an old log file into use again.
- Deleted keys stay deleted, and replaced values replaced, where the note an open
  leaves of an ordered load's place is damaged or cut short. They could come back
  after a second crash. Such an open is now refused, or finds the place another way.
- An open after a crash keeps a merge's inputs until it has read what the merge
  wrote and held its block table to every run its records name. Where a crash
  came in the short time between a merge's end and the removal of its inputs,
  and the merged file was damaged as well, the open removed the inputs, the one
  whole copy of those records, and then answered, or refused the store. It now
  refuses the store with every file in place. After such a crash the open takes
  as long as reading that merge's output does; any other is as it was. Under
  `KeyCheck::Never` nothing is read first.
- An open past a damaged manifest slot that cannot read a segment the older slot
  does not name answers the error and leaves every file in place. At the limit of
  open files, or where the device failed the read, it took the segment for one
  left over from a crash and removed it, with the one copy of its records.
- A key whose inline value is longer than 16 MiB, with `Options::inline_bytes`
  raised that far, reads back from a store under a cipher, where it read as
  absent.
- Threads that read a store under a cipher past its cache's bound read what its
  files hold. A read could answer that a good file was damaged, or zeroes.
- The writer's block cache makes room for the forms readers still hold and the
  ones being built, and no longer empties itself during a long pass.
- A store short of memory whose partitions a merge has made more or fewer no longer
  panics with an index out of bounds. A `commit`, or the writer's next scan, could;
  no acknowledged write was lost.
- A `commit`, or a scan of the writer's, returns where the block cache's bound is
  below what one block of long values takes, as under a small
  `Options::scan_cache_bytes`. It could run for ever once a seal or a merge had
  landed.
- A batch of more than one memtable addresses is refused at its `commit`, where
  it panicked. One whose keys pass what a segment's key section holds is sealed
  in several segments, where the store acknowledged it and then sealed nothing
  more.
- A scan or a seal over 4 GiB of unsealed keys answers an error, where it
  panicked.
- A key of 2^30 values or more is written as several extents, where it was
  refused, and with it every merge of its range.
- A `SegmentWriter` that writes values into its index (`set_inline_max`) holds
  its blocks to a bound in memory while it writes, and puts the rest in a file
  beside the segment. It held them all.
- A `flush` whose keys fall in many partitions holds a bounded number of files
  open. It held two or more for each, so a store of some five hundred
  partitions could fail with too many open files.
- A read or a scan of a key whose newest sealed record is damaged after the store
  was opened gives the damage as an error and hands over nothing of the key. It
  could hand over the value that record had replaced or deleted, a point read
  with no error at all.
- An open after a failed sync reads what the device holds, and not what the page
  cache kept of it.
- A creation makes its directory's own name durable in the parent, and the first
  commit after a checkpoint is opened makes its log file's name durable. A power
  cut could take that commit, synced and answered `Ok`.
- A store whose log file was gone, or had one bit flipped in a commit that later
  ones followed, opened without those commits and with no error. The open now
  refuses a store with no log file, and damage to a commit that a later write
  knew was durable.
- A read or a scan under `Isolation::Dirty` is of one moment, the staged batch as
  far as it had come, also where the writer leaves an ordered load meanwhile.
- A scan at a commit no longer hands over keys of an ordered load that were
  staged and not committed. One could, by a handle under `Isolation::Latest` or a
  snapshot, once a seal or a merge landed after the writer, or a handle under
  `Isolation::Dirty`, had scanned the batch, and also after the batch was rolled
  back; `read_all` and `count` were right.
- Browser: `ensure` calls that overlap keep what each asked for. A read of a range
  just ensured could throw `SupdbCacheMiss`.
- Browser: a slot offset past 32 bits is refused, as natively, where it was cut.
- Browser: an S3 key may hold any characters, but no segment `.` or `..`.
- A scan made inside another scan's callback, through the same handle, no longer
  panics in a store larger than memory.
- `Db::reader` called inside a scan's callback no longer panics.
- A scan over a tail of unsealed keys holds a part of the block cache's budget
  and no more: the copy of a block stays within an eighth of
  `Options::scan_cache_bytes`, its build within what is free of it, and a walk
  merges 4,096 keys at a time. The builds going on at one time, over every
  handle, share half of the budget.
- Under `Upkeep::Inline`, a writer that stopped keeping the block forms its
  scans did not reuse keeps them again from its next commit once a reader handle
  is there to scan them. They stayed off until the writer itself scanned, and
  every handle built its own.
- With `ReadAdvice::Prefetch`, a scan asks for the values it walks and not for
  as many keys of every segment.
- A scan no longer fails for a damaged block elsewhere in the partition.
- A compact form's page that changed on the device after the page was checked,
  and no longer reads, is answered from the segment. It could answer an error
  each time, or panic, over a segment that still held the value. A read that had
  given out a value the segment does not hold before it met the change is
  refused, once. A changed page that still reads can answer wrongly, as before.
- A write the device refused while an ordered index was being written was
  told to nobody, and most range scans then left keys out, with no error, also
  after a reopen while the system kept the file's pages in memory; point reads
  were right. The store now answers the failure and takes no further commit until
  it is reopened, and the first open by this release makes every such index again.

## 0.1.0 (2026-12-03)

The first tagged release: the engine, the browser reader and the benchmark
suite.
