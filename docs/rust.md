# Using Supdb from Rust

```toml
[dependencies]
supdb = { git = "https://github.com/bfulton/supdb" }
```

It needs Rust 1.95 or later. The engine runs on little-endian Unix. Choosing a layout at run time and
encrypting a live store need Linux, and `wasm32-unknown-unknown` gets the
reader alone.

## Building

A program builds the engine under its own release profile, and cargo's default
one links without whole-program optimization for a baseline machine, which is
[slower in every workload measured](measurements.md#the-engine-under-a-dependents-profile).
The benchmark suite measures the engine built as below, so a program that wants
the engine it measured sets the same, in its own `Cargo.toml`:

```toml
[profile.release]
lto = true
codegen-units = 1
```

and, for a machine that has it, `RUSTFLAGS="-Ctarget-cpu=x86-64-v3"`. The engine
picks the instructions of its checksum and of its compressed form when it runs,
whatever the target.

## A store

`Db::create` makes a store in a directory that is absent or empty and
refuses any other. `Db::open` opens a store and refuses a directory that
holds none.

```rust
use supdb::{Db, Options};

let mut db = Db::create(std::path::Path::new("./store"), Options::default())?;

db.append(b"user:42", b"logged in");
db.append(b"user:42", b"opened report");
db.put(b"config", b"v2");            // replaces every value of the key
db.commit()?;                        // the durability point: Err is none of the batch

db.append(b"user:42", b"mistyped");
db.rollback()?;                      // drop what is staged

let mut tx = db.begin();             // atomic: all of it or none of it
tx.append(b"user:42", b"logged out");
tx.put(b"user:43", b"logged in");
tx.delete(b"config");
tx.commit()?;                        // or tx.abort()

db.put_if(b"config", None, b"v3")?;  // only where the newest value is the one named
db.close()?;
```

A key is up to 65,535 bytes and orders by its bytes. A key's values keep the
order they were appended in.

## Reads

```rust
db.read_all(b"user:42", |v| println!("{}", String::from_utf8_lossy(v)))?;
let n = db.count(b"user:42")?;       // a lookup, not a read

db.scan(b"user:", 100, |key, value| { /* from a key on, in key order */ })?;
db.scan_range(b"user:1", b"user:5", 100, |key, value| { /* below an end */ })?;
db.scan_prefix(b"user:", 100, |key, value| { /* one prefix */ })?;

let page = db.scan_page(b"user:", 100, |key, value| { /* one page */ })?;
// page.next: where the next page starts; None once a page comes back short
```

A read lends each value where it lies, for the length of the callback. The
limit of a scan counts keys, each scan reads one state of the store however
long it is, and it returns the number of keys it handed over. Under
`Isolation::Dirty` it may miss some of the staged batch, and never a
committed key, where the writer leaves an ordered load or takes the batch
back while the scan is under way.

## What a store promises

### Commits

- A durable commit is one log append and one `fdatasync`: the WAL's, or, for
  keys that arrive above the store's greatest, by `append` or by `put`, the
  segment they are written into, while the store is in the clear, the live
  table is empty and their values are of at most `Options::inline_bytes`
  (256 by default). In the clear the log's `fdatasync` is followed by a write
  of sixteen bytes that nothing waits for, the header that names what it
  covered (*Damage*, below); if the device refuses it, the next sync answers
  that, as it does for any write to the log. Batches are atomic, and `Txn`
  builds one.
- A commit that returns `Err` has committed none of its batch and left none
  of it staged, so no later commit carries it: a write refused for its size
  fails the commit that would have carried it. `rollback` drops what is
  staged. The one exception is a failed sync: the batch is read by nothing
  from then on, but by a scan of a handle under `Isolation::Dirty` that had
  scanned it while it was staged on an ordered run (`ROADMAP.md`), and
  whether a reopened store holds it is not known until it is reopened.
- A failed sync of any of the store's files, a seal that fails, and a
  write that cannot be put back are kept: from then on the store refuses
  every commit, `sync`, `flush` and `settle`, in the failure's own words,
  until it is reopened, a commit before anything of its batch reaches the
  log. Reads go on, and the reopen replays every log no manifest covers.
- `Options::sync` says when a commit is durable. `Always`, the default, has
  synced it when the call returns. `EveryN(n)` syncs once in `n` commits, so
  a machine's crash takes at most the last `n`, and a crash of the process
  none, unless the device had refused some of them, which a sync alone is sure
  to hear of. `Explicit` promises nothing until `sync`, `flush` or `close`, and
  a crash of the process takes what came after the last of those too. Under
  each, what a crash leaves is a prefix of the commits, every one whole.
- Under a policy that syncs at the commit, no other handle reads a batch
  until its sync has returned. Between the syncs of `EveryN`, and under
  `Explicit`, a handle reads a batch from its commit.
- Under `EveryN` and `Explicit` a run of ordered appends keeps its records in
  memory until the device has taken them, so that no read depends on a page
  the device may yet refuse: a few megabytes where the device keeps up with
  the writer, and at most what a table holds before it is sealed, for each run
  whose segment has not landed.

### Damage

- The log is laid in 4096-byte pages, each beginning with a header that
  names the commits a sync had made durable when the header was written. In
  the clear the last page is given a new one after each sync; under a cipher
  the page a commit begins in is given one at the commit. Damage to a commit a
  header names is refused at the `open`, the directory as found, and so is the
  log cut short of a commit a header it keeps names. The header written after a
  sync is not synced itself, so a power cut may take it: damage to the last
  commit synced then reads as the log's end, as a torn write does, and so does
  a cut that takes the headers naming what it took. Under a cipher damage to
  the last commit synced reads so after any crash.
- After a crash the `open` reads what the log says was synced through the
  page cache. Damage on the device under a page the cache still holds, or that
  comes after the `open`, fails the seal that would write those commits to a
  segment, and the log stays; a read before that seal may answer the damaged
  bytes.
- Every data block and every piece of the key index is checksummed: a damaged
  key index fails the open, and a damaged block fails the read that reaches
  it, rather than answering wrongly.

### Keys

- Every hash of a key is keyed: each live table draws a seed when it is made,
  and each segment carries the seed its index was built under, the sealed
  table's or one its merge drew. A key's slot is nobody's to compute until
  its keys are all in, so keys chosen to share one cost what random keys do.

### Format versions

A store records its format version in its manifest: 4 for a
store of files and 5 for a store kept in one file (`supdb::STORE_FORMAT`).
[`docs/layout.md`](layout.md) gives every file of both to the byte.
This release also opens a store of version 2, which v0.1.0 wrote, or 3, a
v0.1.0 store kept in one file, and rewrites both of its manifest slots in
this release's version at open, so a release before this one then refuses
the store. A store of any other version, older or newer, is refused at
open with an error that names its version and the versions this release
reads, before anything in its directory is swept, replayed or written.
Each file also carries a magic that moves whenever an older reader would
misread it, so a reader refuses the file rather than serving wrong bytes.

### One open at a time

A store is open in one place at a time. A second open, from another process
or from the same one, fails at once while the first holds the store's
`LOCK`, and the lock goes with the process that holds it. A close gives it
up at once, whether or not a child the process forked still holds a copy of
its descriptors.

A store does not cross a `fork`. In the child, every call of an inherited
`Db` that promises durability (`commit`, `sync`, `flush`, `seal`, `settle`,
`close`) answers an error, whatever its parent is doing, and dropping it
writes nothing and waits for nothing. Nothing else of it, a read included,
is to be called there: it may wait for a thread the child does not have, and
under a cipher every read through an inherited handle is refused
(`ErrorKind::Refused`), since the memory the plaintext is in is the parent's
too. The child ends with `exec` or `_exit`. To open a store in the child,
close every store the parent has open before the fork: a store's own threads
may otherwise hold a lock as the process forks, and the child waits for it. A
child made by the `clone` system call directly, past the C library, is not
seen, and is not to touch the store at all.

### Who can read a store's files

A store makes its directory and its files with the modes the process's
umask leaves, as any program does: under the usual one, 022, every user of
the machine can read them, a store under the kernel's key among them while
the kernel holds the key. Where others use the machine, make the directory
first with mode 0700 and create the store in it, or set the umask to 077.

### A store's files

A relative path is resolved when the store is created or opened, so the
process may change its working directory after. The store's directory is not
to be renamed or moved while the store is open.

A store's files are the store's alone while it is open. Its segments, and
the log files an open found, are read through mappings, so a page a read
reaches that the file no longer holds ends the process with `SIGBUS`, as it
does any reader of a mapped file: a file cut short or changed by another
process under a running store, or a media error under a mapped read. The
store itself never changes a byte it reads so: no segment is written once it
is named, and of a log file it found it cuts a torn tail alone, which no read
reaches. It writes its files with calls that return their errors, never
through a mapping. Answering either cause as an error
would cost every read: a copy of the bytes in place of the mapping, or a
handler of the process's signals, which are the host's and not a
library's to take.

## Errors

Every call answers with `supdb::Error`, whose `kind()` is what a program
matches on and whose text names the step that failed:

| `ErrorKind` | What happened |
|---|---|
| `Io` | the system refused a step: a device error, a limit, a permission |
| `Damaged` | the store's bytes fail a check |
| `Exists`, `NoStore` | `create` over something, or `open` over nothing |
| `Locked` | the store is open elsewhere |
| `Refused` | the call was wrong: a key too long, a write out of place |
| `Unsupported` | a format, an option out of its bounds or a combination of options this release does not take |
| `WrongKey` | the key or the cipher does not fit the store |
| `Kept` | an earlier failed sync or seal, answered until the store is reopened |
| `Internal` | a fault of the library's own |

A mistake in a call is never reported as damage.

## Readers on other threads

Readers on other threads, beside the writer, with no lock between them: a
`Reader` has the read API, reads whatever the writer has committed, and
holds a snapshot when asked to.

```rust
use supdb::{Db, Isolation, Options};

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
db.commit()?;                        // the reader sees this from here on
```

## Checkpoints

A checkpoint: the store as of the call, made a store of its own at a path
that does not exist yet. The segments are hard-linked where the path is on
the store's filesystem and that filesystem has hard links, so it costs a
flush and takes no space until the live store's merges retire what the two
share; elsewhere, and from a store kept in one file, they are copied.
A checkpoint is of a store in the clear: under either encryption it is
refused.

A copy of a store's files made in any other way is to be synced by whoever
makes it. Its log calls synced what was synced in the store it was made of.

```rust
db.checkpoint(std::path::Path::new("./store-backup"))?;
let backup = Db::open(std::path::Path::new("./store-backup"), Options::default())?;
```

## A write-once segment

A write-once segment: sorted input in, one immutable file out, read by the
same reader the store uses.

```rust
use supdb::{Blob, MmapBytes, SegmentOptions, SegmentWriter};

let path = std::path::Path::new("./day.sup");
let mut w = SegmentWriter::create(path, &SegmentOptions::default())?;
w.set_inline_max(256);                // values up to this long lie in the index; 0, none
for (key, values) in sorted_input {   // keys in byte order
    w.begin(key)?;
    for v in values { w.value(v); }
    w.end()?;
}
w.finish(1)?;

// Safety: nothing cuts the file short or writes it while it is mapped.
let seg = Blob::open(unsafe { MmapBytes::open(path) }?)?;
seg.read_all(b"term", |v| { /* zero-copy borrow into the mapping */ })?;
```

Nobody uses the file before `finish` has answered `Ok`. A key a call refuses
(`ErrorKind::Refused`: out of order, a duplicate, too long) is not in the file,
and the writer goes on to the next. After any other error `finish` answers `Ok`
only over a file with nothing missing; where it does not, make the segment again
from the input.

`finish` syncs the file's bytes. The directory entry is the caller's to make
durable, by an fsync of the directory.

A segment's head reserve is what lets a reader's first probe cover the index
without a second round trip, and it has to be sized before the first key is
written. `supdb::reserve` computes it rather than guessing, so a small segment
does not carry a large one's worth of zeroes. With the whole input in hand,
`SegmentWriter::write_sorted` does it for you. Without: run the lengths through
`reserve::Planner`, which holds aggregates rather than records, then stream
through `SegmentWriter::create_with(path, opts, write, reserve)`, which takes
the per-file settings -- compression, inline runs, sync spreading -- and the
reserve together, since all of them must be set before the first key.

The same segment reads in a browser, over ranged HTTP from a Web Worker:
see [the browser reader](../web/README.md).

## Encryption

A segment can be published encrypted, and a store kept under a key, by the
kernel or by a cipher you supply: see [encryption](encryption.md).
