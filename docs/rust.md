# Using Supdb from Rust

```toml
[dependencies]
supdb = { git = "https://github.com/bfulton/supdb" }
```

It needs Rust 1.95 or later. The engine runs on 64-bit little-endian Unix; the
checks run it on Linux on x86-64 and arm64, and on macOS on arm64. Choosing a
layout at run time and encrypting a live store need Linux, and
`wasm32-unknown-unknown` gets the reader alone.

## Building

A program builds the engine under its own release profile, and cargo's default
one links without whole-program optimization, which is
[slower in every workload measured](measurements.md#the-engine-under-a-dependents-profile).
The benchmark suite measures the engine built as below, so a program that wants
the engine it measured sets the same, in its own `Cargo.toml`:

```toml
[profile.release]
lto = true
codegen-units = 1
```

and, for a machine that has them, `RUSTFLAGS="-Ctarget-cpu=x86-64-v3
-Ctarget-feature=+pclmulqdq"`. The engine
picks the instructions of its checksum and of its compressed form when it runs,
whatever the target.

## A store

`Db::create` makes a store in a directory that is absent, empty or left by a
creation that never finished, and refuses any other with `ErrorKind::Exists`.
`Db::open` opens a store and never makes one: where there is none it answers
`ErrorKind::NoStore`.

```rust,no_run
use supdb::{Db, Options};

fn write() -> supdb::Result<()> {
    let mut db = Db::create(std::path::Path::new("./store"), Options::default())?;

    db.append(b"user:42", b"logged in");
    db.append(b"user:42", b"opened report");
    db.put(b"config", b"v2");            // replaces every value of the key
    db.commit()?;                        // the durability point

    db.append(b"user:42", b"mistyped");
    db.rollback()?;                      // drop what is staged

    let mut tx = db.begin();             // atomic: all of it or none of it
    tx.append(b"user:42", b"logged out");
    tx.put(b"user:43", b"logged in");
    tx.delete(b"config");
    tx.commit()?;                        // or tx.abort()

    db.put_if(b"config", None, b"v3")?;  // only where the newest value is the one named
    db.close()?;
    Ok(())
}
```

A key is up to 65,535 bytes and orders by its bytes. A value is up to a little
under 4 GiB (`MAX_VALUE_LEN`), and a batch up to [what one memtable
holds](design.md#the-data-model-and-the-api). A key's values keep the order they
were appended in.

Under `Atomicity::Batch`, the default, a write is staged until the next commit.
`sync`, `flush`, `seal`, `close` and `checkpoint` each commit what is staged
before they do anything else, but for a `checkpoint` refused for its path or for
the store's encryption. `rollback` drops it, and so do a `commit` that
answers `Err`, a transaction refused for a size, a `Db` dropped without `close`,
and a crash. `settle` leaves it staged.

## Reads

```rust,no_run
use supdb::Db;

fn read(db: &Db) -> supdb::Result<()> {
    db.read_all(b"user:42", |v| println!("{}", String::from_utf8_lossy(v)))?;
    let n = db.count(b"user:42")?;       // a lookup, not a read

    db.scan(b"user:", 100, |key, value| { /* from a key on, in key order */ })?;
    db.scan_range(b"user:1", b"user:5", 100, |key, value| { /* below an end */ })?;
    db.scan_prefix(b"user:", 100, |key, value| { /* one prefix */ })?;

    let page = db.scan_page(b"user:", 100, |key, value| { /* one page */ })?;
    // page.next: where the next page starts; None once a page comes back short

    let mut at = db.cursor(b"user:", 100);   // `scan` one value at a time, copied
    while let Some((key, value)) = at.next_value()? { /* lent until the next call */ }
    Ok(())
}
```

A read lends each value where it lies, for the length of the callback. The
limit of a scan counts keys, and it returns the number of keys it handed over.
The compiler makes a copy of the scan for each closure a program passes, which a
program with many call sites pays in build time and size. Passed as a
`&mut dyn FnMut(&[u8], &[u8])`, they share one copy.
In a store of batches (`Atomicity::Batch`, the default) a scan or a cursor under
`Isolation::Latest` or `Isolation::Snapshot` sees each commit whole or not at
all, however long it runs. Under `Isolation::Dirty` it sees the writer's staged
batch as far as it had come when the read began, and nothing staged after, and
keeps what a rollback drops while it is under way.

## What a store promises

### Commits

These are the promises of `Atomicity::Batch`, the default. Under
`Atomicity::Write` each write stands by itself
([below](#durability-and-isolation)).

- A durable commit is one log append and one `fdatasync`: the WAL's, or the
  segment's that the batch is written into. One that begins a new log file also
  syncs the directory. A batch goes into a segment where its keys arrive above
  the store's greatest, by `append` or by `put`, with values of at most
  `Options::inline_bytes` (256 by default), while the live table holds
  nothing and
  the store is in the clear. Batches are atomic, and `Txn` builds one.
- Beside scans, a commit may also wait for the store's own thread to file recent
  writes for them (`Options::upkeep`).
- A commit that returns `Err` has committed none of its batch and left none
  of it staged, so no later commit carries it: a write refused for its size, or
  for want of memory, fails the commit that would have carried it. `rollback`
  drops what is staged. A failed sync is the exception: no read returns that
  batch again until the store is reopened, and only then is it known whether the
  device holds it.
- `put_if` and `delete_if` answer for their own write: an `Err` that is not `Kept`
  leaves the batch as it was, without that write, and no commit answers it again.
  Where an earlier failure waits for the next commit, which will drop the batch,
  they answer a copy of it and stage nothing.
- An `Err` of `sync` or `flush` does not say whether the staged batch was
  committed before it or dropped. A caller that must know calls `commit` before
  either: an `Err` of that is the batch's, and after its `Ok` an `Err` of the
  `sync` or the `flush` leaves the batch committed.
- A failed sync of any of the store's files, a seal that fails, and a write that
  cannot be put back are kept: from then on every commit, `sync`, `flush`,
  `settle` and `close` answers `ErrorKind::Kept`, with the failure's own words
  in it, until the store is reopened, a commit before anything of its batch
  reaches the log. A write refused before the failure and not told of yet is
  told of first, by the next commit, `sync` or `flush`, once. Reads go on, and
  the reopen replays every log no manifest covers. The first open once a failing device is well may answer the device's
  error once more, which the system tells late; the open after it goes on.
- `Options::sync` says when a commit is durable. `Always`, the default, has
  synced it when the call returns. `EveryN(n)` syncs once in `n` commits, so
  a machine's crash takes at most the last `n - 1` that returned. `Explicit` and
  `Unlogged` promise nothing until `sync`, `flush` or `close`, and a crash of the
  process takes what came after the last of those too. Under each, what a crash
  leaves is a prefix of the commits, every one whole. [Which to
  open](#durability-and-isolation) is below.
- Under a policy that syncs at the commit, no other handle reads a batch
  until its sync has returned, but one under `Isolation::Dirty`. Between the
  syncs of `EveryN`, and under `Explicit` and `Unlogged`, a handle reads a batch
  from its commit.
- Under every policy but `Always` a run of ordered appends keeps its records in
  memory until the device has taken them, so that no read depends on a page
  the device may yet refuse: a few megabytes where the device keeps up with
  the writer, and at most what a table holds before it is sealed, for each run
  whose segment has not landed.
- `sync` makes the commits before it durable, and is all that durability needs.
  `flush` is for a program about to read a lot: it also waits for a merge that
  is running and rewrites each partition the new writes fall in, so a few writes
  scattered over the whole key range rewrite the whole store. With
  `Options::partition_on_flush` off it writes the new data alone and leaves the
  rest to a merge in the background.

### Durability and isolation

Two options say what a store promises, and a handle says what it reads. The
defaults promise the most.

`Options::sync` is when a commit is durable:

| `SyncPolicy` | a killed process loses | a power cut loses | for |
|---|---|---|---|
| `Always`, the default | nothing | nothing | data with no other copy |
| `EveryN(n)` | nothing | the last `n - 1` commits at most | a device whose syncs bound the writer |
| `Explicit` | commits since the last `sync`, `flush` or `close` | the same | a program with its own points to be durable at, which are cheap here: a `sync` writes a log |
| `Unlogged` | the same, and so does a `Db` dropped without `close` | the same | data that can be made again: no commit pays for a log, and a `sync` costs a `flush` |

`Options::atomicity` is what is seen, and kept by a crash, as a whole:

| `Atomicity` | what is whole | who writes | `rollback` | a `Txn`'s commit |
|---|---|---|---|---|
| `Batch`, the default | a commit's writes together | the `Db` | drops what is staged | lands whole |
| `Write` | each write by itself, seen by every read from when its call returns | [any handle, on its own thread](#writers-on-other-threads) | drops nothing | lands write by write |

`Write` is taken with `SyncPolicy::Unlogged` alone, and an open under any other
policy is refused (`ErrorKind::Unsupported`).

`Reader::set_isolation` is what a handle reads:

| `Isolation` | under `Batch` | under `Write` |
|---|---|---|
| `Latest`, the default | every commit before the read, and none of a batch in the making | every write before the read; a scan or a cursor reads each key as it was at a moment of its own |
| `Snapshot` | the last commit before `Reader::snapshot`, until `release` | every write before `Reader::snapshot`, until `release` |
| `Dirty` | the writer's staged batch too | as `Latest` |

### Damage

- Damage to a commit that a later write knew was durable is refused at the
  `open`, with the directory as found, and so is a log cut short of a commit that
  a page it kept names. Damage among the commits of the last sync reads as the
  log's end, as a torn write does.
- Damage that takes a commit together with everything written after it, such as
  a file cut short, its end zeroed, or one sector lost that the last two commits
  share, reads as the end as well: the open answers `Ok` without those commits,
  acknowledged ones among them, since nothing left on the disk that can be
  checked says they were there.
- Both hold for the log and for the file an ordered load writes.
- The manifest's second slot is there for a slot torn by a crash, and is no
  second copy against damage. Where the newer slot is damaged later, the open
  takes the older one while every segment and log file it needs still stands.
  Once a merge has folded one of those segments away, or the store has retired
  one of those log files, the open is refused, with the directory as found.
- A store's data blocks and key index are checksummed, the blocks unless the
  store is written or opened with `SegmentOptions::checksums` off. A damaged
  block fails every read that reaches it, and under a cipher every read of the
  store after the first. A damaged key index fails the open, or under a cipher
  or `KeyCheck::AtFirstRead` the first read that reaches it and every read after
  that one, of any key, until the store is opened again; `KeyCheck::Never`, in
  the clear, leaves it unchecked. Each checksum is verified once while the store
  is open, not each time the system reads a page in again. So where the device
  later returns other bytes for a page it gave whole before, with no error, a
  read may answer a wrong value or miss a key. Under a cipher what is read from
  a segment is checked each time it is decrypted.
- In a store in the clear, no file says which store it belongs to. A whole,
  undamaged file of another store, or of an older copy of the same one, put in
  place of a file of the same name is taken without an error wherever its range
  and its place fit, and reads then answer from it. A segment that holds no key
  fits any range.

[The design](design.md#crashes) says how.

### Format versions

A store records its format version in its manifest, 4 in this release
(`supdb::STORE_FORMAT`). [`docs/layout.md`](layout.md) gives every file, in the
clear, to the byte. A store kept in one file, which no documented option makes,
is of version 5. This release also opens a store of version 2 or 3, which v0.1.0
wrote, and rewrites both of its manifest slots in its own version at the open,
so v0.1.0 then refuses the store: keep a copy if you may go back. A store of any
other version, older or newer, is refused at the open with an error that names
its version and the versions this release reads, before anything in its
directory is swept, replayed or written.

That open checks every key index before it writes, but under a cipher, whose
reads check it. Where a kill had left the older slot a second way to the records
of a segment, by the log or by a merge's inputs, it reads that segment whole as
well, except under `KeyCheck::Never`. A segment that fails either check refuses
the open, with every file as it was.

Each file also carries a magic that moves whenever an older reader would
misread it, so a reader refuses the file rather than serving wrong bytes.

### One open at a time

A store is open in one place at a time. A second open, from another process or
from the same one, fails at once while the first holds the store's `LOCK` and
the lock on its directory. The lock on the directory keeps a second open out
where `LOCK` was removed by hand. An open waits up to three seconds for another
holder of the directory's lock, since a program that sweeps old files, as
`systemd-tmpfiles` does in `/tmp`, holds it for a moment, and is refused where
that one holds on. A program that holds the directory locked shared (`flock`)
does not keep the store from opening: the store then asks for that lock again at
each log file or run it closes and at each flush, and has `LOCK` alone until it
gets it. A filesystem that locks no directory, and a store under a cipher, have
the first alone. A close gives both up at once, whether or not a child the
process forked still holds a copy of its descriptors. A process that dies
without a close gives them up as it ends, unless a child it forked is still
running: they are then held until that child ends or calls `exec`.

A store does not cross a `fork`. In the child, every call of an inherited
`Db` that promises durability (`commit`, `sync`, `flush`, `seal`, `settle`,
`close`) answers an error, whatever its parent is doing, and dropping it
writes nothing and waits for nothing. Nothing else of it, a read included,
is to be called there: it may wait for a thread the child does not have, and
under a cipher every read through an inherited handle is refused
(`ErrorKind::Refused`), since the memory the plaintext is in is the parent's
too. The child ends with `exec` or `_exit`. To open a store in the child,
close every store the parent has open, and drop its handles, before the fork: a
store's own threads may otherwise hold a lock as the process forks, and the
child waits for it. A child made by the `clone` system call directly, past the C
library, is not seen, and is not to touch the store at all.

### Who can read a store's files

A store makes its directory and its files with the modes the process's
umask leaves, as any program does: under the usual one, 022, every user of
the machine can read them, a store under the kernel's key among them while
the kernel holds the key. Where others use the machine, make the directory
first with mode 0700 and create the store in it, or set the umask to 077.
Whoever can read the directory or its `LOCK` can also [keep the store from
opening](#one-open-at-a-time), by an exclusive `flock` on either, or on `LOCK`
alone where the store is under a cipher; the same mode prevents it.

### A store's files

A relative path is resolved when the store is created or opened, so the
process may change its working directory after. The store's directory is not
to be renamed or moved while the store is open.

A store's files are the store's alone while it is open. Its segments are
read through mappings, so a page a read reaches that the file no longer
holds ends the process with `SIGBUS`, as it does any reader of a mapped
file: a file cut short or changed by another process under a running
store, or a media error under a mapped read. The store itself never
changes a file it has named, and writes its files with calls that return
their errors, never through a mapping. Answering either cause as an error
would cost every read: a copy of the bytes in place of the mapping, or a
handler of the process's signals, which are the host's and not a
library's to take.

A store grows by adding partitions of `Options::partition_bytes`, 64 MiB by
default. At rest each takes two of the process's memory mappings, four under a
cipher, and one more while it has a second layout; and the process keeps
seventeen for the starts of its stores' threads. A flush whose keys fall in
every partition holds about eight a partition at its peak, or twelve under a
cipher. So by arithmetic Linux's default of 65,530 a process
(`vm.max_map_count`) stops such a flush near 500 GiB, or 340 GiB under a cipher.
A store at rest reaches it near 2 TiB where its partitions are full, and from 0.9
TiB where they are half full, past which small ones are joined; under a cipher at
half of those or less, and in the clear with second layouts at two thirds or
less. Past it a `flush` or a `close`
answers an error, and nothing committed is lost. Raise the setting, or the
partitions' size, before that.

The files take more room than the live data: values written over stay until
their range is merged, and a merge's outputs stand beside its inputs until it
lands. [Space](design.md#amplification) lists what is kept. A snapshot that is
held keeps the files it reads until its release. A delete frees nothing while it
stands among the unsealed writes, where `settle` leaves it: after the last
deletes, `flush` gives their space back.

Of the filesystem it is on and of the kernel, a store asks:

- a rename within a directory that is atomic, replaces the file of that name, and
  is let through while the file is open;
- `flock` on a file, and under a cipher on the directory, where the writers of
  its marker take turns by it, seen by every process that can open the store;
- files that can be mapped, shared, for reading;
- `fdatasync` and `fsync` of a file and `fsync` of a directory that return once
  the device holds what they cover. Every promise under *Commits* rests on these,
  and a network filesystem's often do not mean it;
- under a cipher, memory files (`memfd_create`), their pages [taken
  back](encryption.md#under-a-cipher-you-supply) (`madvise` with `MADV_REMOVE`), and the
  kernel's random bytes (`getrandom`).

`Db::create` makes each of these calls but the rename of an open file before it
returns. Where one is refused it answers an error that names the call and leaves
no store. An open of a store carried to such a place answers in the same words.

A store does without hard links, `fallocate`, `sync_file_range` and the
encryption policy's `ioctl` where they are refused. Without links, a run of
ordered writes is copied into its segment when it closes, which takes the run's
bytes on the device twice until the segment has landed; and after a failed sync
of its directory, which a store with links makes good by itself, every commit is
refused until the store is reopened.

### What a store takes from the program

- **Memory.** A table of unsealed writes, of `Options::seal_bytes` (32 MiB) at
  first, smaller once a store of up to 230 MiB has partitions and [growing with
  the store](design.md#amplification) past that, and up to three more being
  sealed. A cache of merged scan results, the writer's, and as much again for
  the handles that scan, or twice that while some sit idle
  (`Options::scan_cache_bytes`). Up to 16 MiB of ordered indexes on their way to
  their files. The tables being sealed and the cache each
  start from an eighth of the memory, and the cache grows into what the store's
  files leave free. The memory is the limit of the process's control group, or
  the machine's where it has none. State `Options::memory_budget` where the
  process has other uses for its memory or opens several stores. A store in the
  clear reads its files through mappings, which are the kernel's page cache; one
  under a cipher keeps [a cache of its own](encryption.md).
- **Threads.** `supdb-maint` while it is open, `supdb-upkeep` from its first
  commits on, and a third under a cipher, `supdb-pager`; `supdb-trim` from the
  first time the store has much memory to free or to give back; others for the
  length of an open, and while a seal, a merge or a layout is made. Every name
  starts with `supdb-`, and is the system's: a panic's message calls most of
  them `<unnamed>`. At rest all sleep but two, which wake for a moment.
  `supdb-maint` does up to once a second while segments wait for a merge or it
  watches the memory, and a hundred times while it has the store read from a
  [second layout](design.md#forms). `supdb-pager` does fifty times a second.
  Unless you state its cache's size, it looks at the process's memory in five of
  them, or, while the cache is within 32 MiB of what it may hold, wakes two
  hundred times and looks in fifty. The stores of one process share those looks,
  but for one whose memory you state, which reads its own count of what it
  holds.
- **Signals.** It installs no handler and blocks no signal. Its threads take the
  signal mask of the thread that makes them: the one that opens the store, and
  later the one that writes to it. A program that handles signals on one thread
  keeps them blocked on every thread that uses the store.
- **The heap.** With glibc 2.33 or later, a store that has freed much memory
  calls `malloc_trim`, as it runs and at its close, whether or not memory is
  short. That gives back the free pages of the whole process's heap, and another
  thread's `malloc` or `free` may wait meanwhile.
- **The environment.** It reads no variable.

## Errors

Every call of a store answers with `supdb::Error`, whose `kind()` is what a
program matches on. Where the system refused a step, `raw_os_error()` has its
code, and the text says what the store was doing and to which file:

| `ErrorKind` | What happened |
|---|---|
| `Io` | the system refused a step: a device error, a limit, a permission |
| `Damaged` | the store's bytes fail a check |
| `Exists`, `NoStore` | `create` over a store or another program's files, or `checkpoint` to a path that exists; `open` where there is no store |
| `Locked` | the store is open elsewhere, another program holds its directory locked, or another `checkpoint` is being made at the path |
| `Refused` | the call was wrong: a key too long, a write out of place |
| `Unsupported` | a format, an option out of its bounds or a combination of options this release does not take |
| `WrongKey` | the key or the cipher does not fit the store |
| `Kept` | a failure the store keeps, such as a failed sync or seal: the answer of the call that meets it and of every commit, `sync`, `flush`, `settle` and `close` after it, until the store is reopened |
| `Internal` | a fault of the library's own |

A mistake in a call is never reported as damage.

### When the disk is full

What a full disk refuses says what to do next. In each case the error a call
answers is `Io`, with `raw_os_error()` 28 (`ENOSPC`), or `Kept`:

- **A commit's own write.** The commit answers `Io` and none of its batch is in
  the store. Once there is room, stage the batch again and commit it: the store
  goes on without being reopened. After a refused commit of keys that arrive in
  order, the next write needs room for the index of those already committed too,
  and for the whole segment of them under a cipher, or where the filesystem has
  no hard links. Under `Atomicity::Write`, which has no batch, the writes stand,
  and the next call that finds room writes them. Until there is room, a write
  that would end the ordered load they are of is not taken, while one that goes
  on with it is; and once they have come to the size a table is sealed at
  (`Options::seal_bytes`, or a tenth of the store) none is. The next call says
  so, `a write was not taken` and then the device's error, and until one has, no
  such write is tried again.
- **A seal's segment, or a manifest slot.** The store keeps the failure. Every
  commit, `sync`, `flush`, `settle` and `close` after it answers `Kept`, once a
  write refused before it has been told of, and freeing space changes nothing
  until the store is dropped and opened again.
  Reads go on. The open replays the log, so every commit that was durable is
  there.
- **A merge's output.** No commit fails, and the merge is made again later. A
  `flush`, `settle`, `checkpoint` or `close` that waits for it answers `Io`.

A commit can also answer a failure that came before it, and then it commits
nothing. Any other failure of the store's own thread is answered once, by the
next commit. In the clear a damaged segment that is due to be merged is answered
by one commit after each seal that lands, for as long as that merge is due. The
failure of a merge that no write made due, such as one the `open` began, is
answered by no commit. Stage the refused batch again, but not under
`Atomicity::Write`, where its writes stand and an `append` made again is a
second value. A `close` that meets one goes on, commits what is staged, and
answers it once every commit is durable. A second one, met by the same step of
the close, ends it. Where it met several its answer tells of each kind.

## Readers on other threads

Readers on other threads, beside the writer: a `Reader` has the read API, reads
whatever the writer has committed, and holds a snapshot when asked to. There is
no lock between the two, but under `Atomicity::Write` a read may wait for a
write being made to its key, and a write for a read of its key.

Beside the one writer, reads under `Isolation::Latest`, the default, are
linearizable. A read sees every commit that had returned when it began, and
never an older state than one a read that had ended by then saw, through
whichever handle. A read or a scan is of one state, and the next may be of a
newer one. A snapshot is taken as a read is made, and stays there. Where handles
write too (`Atomicity::Write`) a read of one key is of one moment and a scan is
not: see [Writers on other threads](#writers-on-other-threads).

One read is older. A read made inside another read's callback, or through a
handle while one of its cursors stands, is part of that read or cursor and sees
the state it began with, unless the callback has changed the handle's isolation
since or taken a snapshot. Under `Atomicity::Write` the live table of that state
goes on taking writes, which such a read may see, and a write through the handle
itself moves its reads to the store as it is. A thread that keeps a cursor and
wants the latest state reads through a second handle (`Db::reader`).

A `Db` has the same read calls, and its own reads always see everything it has
written, what is staged included. `snapshot`, `set_isolation` and `release` do
nothing on a `Db`: they are a reader's.

```rust,no_run
use supdb::{Db, Isolation, Options};

fn beside() -> supdb::Result<()> {
    let mut db = Db::create(std::path::Path::new("./store"), Options::default())?;
    let reader = db.reader()?;           // one per thread; `Send`, not `Sync`
    let t = std::thread::spawn(move || {
        let mut n = 0;
        reader.read_all(b"user:42", |_v| n += 1).unwrap();   // every commit before it
        reader.snapshot();               // the store as of now, until `release`
        reader.scan(b"user:", 100, |_k, _v| {}).unwrap();
        reader.release();
        reader.set_isolation(Isolation::Dirty);   // the writer's staged batch too
        n
    });
    db.append(b"user:42", b"logged in");
    db.commit()?;                    // the reader sees this from here on
    t.join().unwrap();
    Ok(())
}
```

## Writers on other threads

A store opened with `Atomicity::Write` takes writes from any thread, each through
a handle of its own, with no lock but the key's own. `Reader::put`, `append` and
`delete` write; `put_if` and `delete_if` write where a key's newest value is
the one expected; and `rmw` puts a value and hands over the ones it replaced.
Each is whole, and every read sees it from when it returns.

The `Db` is still held by one thread at a time, and does what no handle can:
`sync`, `flush`, `close` and `commit`. A `commit` there shows nothing new. It
makes room, and a handle's write that waits for that answers `Ok(false)`, a
conditional one `Ok(CondWrite::Full)`, with nothing written: the table is full,
a snapshot or a scan has closed it, or no handle has written yet or for a while.

Each write stands or fails by itself. A conditional write and a handle's write
answer for their own. A `put`, an `append` or a `delete` of the `Db`'s that the
store did not take, for its size, for want of memory or [for want of room on the
device](#when-the-disk-is-full), is told once, by the next `commit`, `rollback`,
`sync`, `flush` or `close`, which tells of the first alone where there were more.
An `Err` of one of those drops no write the store took, and while a failure waits
to be told the writes after it are made, where nothing refuses them too.

A scan or a cursor there reads each key as it was at a moment of its own, and
the moments of two keys may come in either order. What a scan has handed over, a
read by key finds. For every key at one moment, hold a snapshot
(`Isolation::Snapshot`).

```rust,no_run
use std::sync::Mutex;
use supdb::{Atomicity, Db, Options, SyncPolicy};

fn from_four_threads() -> supdb::Result<()> {
    let options = Options {
        sync: SyncPolicy::Unlogged,
        atomicity: Atomicity::Write,
        ..Options::default()
    };
    let db = Mutex::new(Db::create(std::path::Path::new("./cache"), options)?);
    std::thread::scope(|s| {
        for t in 0..4 {
            let mine = db.lock().unwrap().writer().unwrap();   // a handle that writes
            let db = &db;
            s.spawn(move || {
                for i in 0..100_000 {
                    let key = format!("{t}:{i}");
                    while !mine.put(key.as_bytes(), b"seen at once").unwrap() {
                        db.lock().unwrap().commit().unwrap();   // room, and again
                    }
                }
            });
        }
    });
    db.into_inner().unwrap().close()    // and durable
}
```

A value put over one of the same length is written where that one stands, as long
as its key is in the table those writes go to. A program that writes the same keys
over and over wants a table that holds them all:
`Options::shared_table_bytes` is its size, and by default it is written out
as a segment at a tenth of the store or 32 MiB, whichever is less, until the store
is large. A `sync` writes it out too, so such a program syncs seldom. Where the
number of keys is known, `Options::shared_index_slots` at three a key or more, up
to 268,435,456, makes the index of the handles' table large enough from the
start. Under a limit on memory neither takes more than the limit leaves the
table.

A snapshot there closes the table that every handle writes, where a write has
come to it. That costs the store a seal and has the handles' next writes wait for
a commit, so a program that takes one for every read has the wrong mode. Scans
cost more too while threads write: the blocks that make a short scan cheap are of
tables nothing writes, and stand down until the writes have stopped.

## Checkpoints

A checkpoint: the store as of the call, made a store of its own at a path
that does not exist yet. The segments are hard-linked where the path is on
the store's filesystem and that filesystem has hard links, so it costs a
flush and takes no space until the live store's merges retire what the two
share; elsewhere they are copied, and so is what a store kept in one file
holds in that file.
A checkpoint is of a store in the clear: under either encryption it is
refused, and the store is [copied while it is
closed](encryption.md#backing-up-an-encrypted-store).

```rust,no_run
use supdb::{Db, Options};

fn back_up(db: &mut Db) -> supdb::Result<()> {
    db.checkpoint(std::path::Path::new("./store-backup"))?;
    let backup = Db::open(std::path::Path::new("./store-backup"), Options::default())?;
    Ok(())
}
```

To restore one, open the checkpoint where it is, or copy it into a new or
emptied directory. Copied over a store that still has its files, it is not the
backup: the store's newer files stand beside it and win, or the two histories
mix, and the open may say nothing.

Never write to a checkpoint's files, and never copy them over the store they
came from. The two directories hold the same files under two names, so a tool
that writes a file in place destroys the store and the backup together. A
checkpoint on the store's own disk is also lost with that disk, so copy one that
must outlive it to another.

## A write-once segment

A write-once segment: sorted input in, one immutable file out, read by the
same reader the store uses.

```rust,no_run
use supdb::{Blob, MmapBytes, SegmentOptions, SegmentWriter};

fn publish(sorted_input: &[(&[u8], &[&[u8]])]) -> supdb::Result<()> {
    let path = std::path::Path::new("./day.sup");
    let mut w = SegmentWriter::create(path, &SegmentOptions::default())?;
    // A key's values lie in the index where they come to this or less; 0, none.
    w.set_inline_max(256);
    for (key, values) in sorted_input {   // keys in byte order
        w.begin(key)?;
        for v in *values { w.value(v); }
        w.end()?;
    }
    w.finish(1)?;

    // Safety: nothing cuts the file short or writes it while it is mapped.
    let seg = Blob::open(unsafe { MmapBytes::open(path) }?)?;
    seg.read_all(b"term", |v| { /* zero-copy borrow into the mapping */ })?;
    Ok(())
}
```

Nobody uses the file before `finish` has answered `Ok`. A key a call refuses
(`ErrorKind::Refused`: out of order, a duplicate, too long) is not in the file,
and the writer goes on to the next. After any other error `finish` answers `Ok`
only over a file with nothing missing; where it does not, make the segment again
from the input.

`finish` syncs the file's bytes. The directory entry is the caller's to make
durable, by an fsync of the directory.

A segment read over a network can carry copies of its index's small regions at
its head, so that it opens in one round trip. That room is sized before the
first key: `SegmentWriter::write_sorted` does it where the whole input is in
hand, and `supdb::reserve::Planner` computes it for a stream, for
`SegmentWriter::create_with`.

The same segment reads in a browser, over ranged HTTP from a Web Worker:
see [the browser reader](../web/README.md).

## Encryption

A segment can be published encrypted, and a store kept under a key, by the
kernel or by a cipher you supply: see [encryption](encryption.md).
