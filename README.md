# Supdb

A read-optimized embedded key-multivalue store, in Rust. A key holds an
ordered run of values; appends are cheap, and the on-disk layout spends space
to make point reads and ordered scans fast. One reader serves both a
memory-mapped file on a server and a browser fetching byte ranges out of
object storage: the read path compiles to wasm and answers the same question
from either source.

- A durable commit is one log append and one `fdatasync`: the WAL's, or, for
  keys arriving above the store's greatest, the segment they are written
  into. Batches are atomic, and `Txn` builds one.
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
- Under a policy that syncs at the commit, no other handle reads a batch
  until its sync has returned. Between the syncs of `EveryN`, and under
  `Explicit`, a handle reads a batch from its commit.
- The log is laid in 4096-byte pages, each beginning with a header that
  names the commits a sync had made durable when it was written; the page
  a commit begins in is given a new one at each commit. Damage to a commit
  a header names is refused at the `open`, the directory as found, and so
  is the log cut short of a commit a header it keeps names. Damage to the
  last commit synced, which no header names yet, reads as the log's end, as
  a torn write does, and so does a cut that takes the headers naming what
  it took.
- Data lives in immutable sealed segments behind a flat hash index. Compaction
  partitions by key range, so a read routes to one partition and the recent
  pieces over it.
- Every hash of a key is keyed: each live table draws a seed when it is made,
  and each segment carries the seed its index was built under, the sealed
  table's or one its merge drew. A key's slot is nobody's to compute until
  its keys are all in, so keys chosen to share one cost what random keys do.
- Deletes are tombstones the merge collects. Small runs are stored inline in
  the index record, so reading them touches no data block; a run of one width
  is stored without prefixes and read as a memcpy.
- Every data block and every piece of the key index is checksummed: a damaged
  key index fails the open, and a damaged block fails the read that reaches
  it, rather than answering wrongly.
- A finished segment can be published encrypted and read in place, natively
  and in the browser: an authenticated envelope around the file, under a
  cipher the caller supplies, decrypted once and read after that at the
  plain file's speed.
- A live store opens under a key, either of two ways: the kernel encrypts
  its directory and the store reads as it does without one, or the store
  seals everything it writes under a cipher the caller supplies, on any
  filesystem, and reads through a cache of plaintext of a size the caller
  sets, so a store larger than memory runs in it.

## Benchmarks

The suite in [`bench/`](bench/) measures supdb against LMDB and RocksDB on
ordered and shuffled loads, point reads, ordered scans and mixes in YCSB's
core proportions, over a ladder of store sizes from ten thousand keys to
three million, in memory, and at up to ten million under a memory bound set
on each pass's process, and against floors that read the host with no
engine in the way (a durable framed append, a mapped sequential read, a
dependent load, a fresh page). Every comparison is
guarantee-matched, durable against durable and buffered against buffered.
A run writes one row of raw samples; `bench figures` draws every figure
from the committed rows, and `bench gate` reads a row against the last ten
of its machine class, which catches large drift. A change is gated by
`sh scripts/check.sh quick`, which runs every arm of the quick row in the
suite built at the change and at its base, a process at a time, and fails
a cell of the engine that reads worse at a family-wise five percent; a cell
the pairing cannot resolve is printed with what it could have seen and
judged by nothing. [`bench/DESIGN.md`](bench/DESIGN.md) is the
specification.

What the suite's shape reaches in each engine is said there, and a row is
read with it. Every key of a row holds one 100-byte value, half of it
compressible, but in `multi`, whose keys hold eight; a row of longer values
(`--value-size`), whose values lie in value blocks, or of values that do not
compress (`--compress 0`) is a series of its own, as a row of ids is
(`--keys ids`). The `ycsb-*` mixes take YCSB's proportions and draw their
keys from a Zipfian over the key space itself, whose hot keys lie together,
and `ycsbs-*` from YCSB's own distributions. RocksDB's write buffers are
sized to the store and its `sync` flushes them, so its reads after a load
are of its table files as supdb's are of its segments, and LMDB loads keys
in order with `MDB_APPEND`. Every banked row, the figures' below among
them, was run before both: in the `quick` and `full` rows RocksDB's cells
read its memtable and at most one file beside it, and LMDB's loads are of
plain puts. Each load records the p99 of a commit, and `beside` the tails
of a read and of a commit beside the store's own rewrites, which the row
counts; a figure draws a tail only where its samples hold its quantile. A
held-out workload of ids, one to sixteen values a key and values of 8
bytes to 4 KiB runs in a release's row alone, so no default is chosen on
it.

What the curves show is in the figures, drawn from the committed rows into
[`docs/figures/`](docs/figures/) and held to them by the checks; a summary
in words goes stale with the next row. Three of them, from the newest row of
each scale, on the host class each figure names:

![Point reads across the ladder, durable](docs/figures/full/latest/full-read-reads_per_s-durable.svg)

![Ordered loads across the ladder, durable](docs/figures/full/latest/full-load-ops_per_s-durable.svg)

![Shuffled loads across the ladder, durable](docs/figures/full/latest/full-load-shuffled-ops_per_s-durable.svg)

![Point reads against the store's ratio to its bound](docs/figures/ooc/latest/ooc-read-reads_per_s-by-ratio.svg)

The bounded figure is drawn across rows: a point read's rate against the
store's records over the memory bound, from the rows of one machine at one
commit, under several bounds, one curve per arm, and the same of values
that do not compress beside it (`ooc-read-reads_per_s-by-ratio-c0.svg`,
where such rows are banked). `supdb` is the engine's defaults at the
rows' commit, and `supdb-nozpages` the raw form alone: the default reads
the compact form, a compressed second copy of each partition, which a
bound can hold where it holds neither the raw form nor LMDB's file, and
what the copy costs is in the rows' bytes on disk per byte stored. A
bounded rung's read passes divide their operations by ten times its
ratio to the bound, every arm alike. The rest of the set, every workload
and option, is under `docs/figures/` by scale and machine class, the
figures of ids beside the figures of numbered keys (`latest-ids/`).

### Reproducing a row

The quick ladder runs on a hosted runner from a fork, with no toolchain
installed anywhere:

1. Fork the repository.
2. Under Actions, choose the `ci` workflow and run it by hand on a branch.
   Its `base` input names the commit to pair against, the fork's `main` by
   default: `scripts/base.sh` gives the merge-base of the branch's head and
   it, and the quick jobs pair the suite built at the head against the
   suite built there, the job's log naming it. Its `arms` input takes a comma-separated
   list, `supdb,lmdb` for instance, and pairs those arms alone; empty, it
   pairs every arm.
3. When the `quick` job ends, download its `quick-drift` artifact: the
   head's rounds as rows under `drift/quick/`, one a runner's machine,
   holding the raw samples of every quantity and the machine as the row
   records it, and the figures drawn from them, with the pairing's verdict
   and the series' report of drift in the job's log. The `quick-row` jobs
   take one row of every arm on each hosted platform, each published as a
   `quick-row-<runner>` artifact with one JSON row under `quick/`.
   [`bench/DESIGN.md`](bench/DESIGN.md) names every quantity and says how
   it is measured.

The row's class is the runner's CPU model, and the hosted runners rotate
between several, so the series reads a row against its class once ten rows
of it are committed. A change is measured once, by the run on its branch,
and the `quick-row` rows of a merged change are committed with the next
one.

## Usage

```toml
[dependencies]
supdb = { git = "https://github.com/bfulton/supdb" }
```

A store: append values to keys, commit, read them back. `Db::create` makes a
store in a directory that is absent or empty and refuses any other;
`Db::open` opens a store and refuses a directory that holds none.

```rust
use supdb::{Db, Options};

let mut db = Db::create(std::path::Path::new("./store"), Options::default())?;

db.append(b"user:42", b"logged in");
db.append(b"user:42", b"opened report");
db.put(b"config", b"v2");            // replace: delete and append in one batch
db.commit()?;                        // the durability point: Err is none of the batch

db.append(b"user:42", b"mistyped");
db.rollback()?;                      // drop what is staged

let mut tx = db.begin();             // atomic: all of it or none of it
tx.append(b"user:42", b"logged out");
tx.delete(b"config");
tx.commit()?;                        // or tx.abort()

db.put_if(b"config", None, b"v3")?;  // only where the newest value is the one named

db.read_all(b"user:42", |v| println!("{}", String::from_utf8_lossy(v)))?;
let n = db.count(b"user:42")?;       // costs a lookup, not a read
db.scan(b"user:", 100, |key, value| { /* in key order */ })?;
let page = db.scan_page(b"user:", 100, |key, value| { /* the same */ })?;
// page.next: where the next page starts; None once a page comes back short
db.close()?;
```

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

A checkpoint: the store as of the call, made a store of its own at a path
that does not exist yet. The segments are hard-linked where the path is on
the store's filesystem, so it costs a flush and takes no space until the
live store's merges retire what the two share; elsewhere they are copied.
A checkpoint is of a store in the clear: under either encryption it is
refused.

```rust
db.checkpoint(std::path::Path::new("./store-backup"))?;
let backup = Db::open(std::path::Path::new("./store-backup"), Options::default())?;
```

A write-once segment: sorted input in, one immutable file out, read by the
same reader the store uses.

```rust
use supdb::{Blob, MmapBytes, SegmentOptions, SegmentWriter};

let path = std::path::Path::new("./day.sup");
let mut w = SegmentWriter::create(path, &SegmentOptions::default())?;
for (key, values) in sorted_input {   // keys in byte order
    w.begin(key)?;
    for v in values { w.value(v); }
    w.end()?;
}
w.finish(1)?;

let seg = Blob::open(MmapBytes::open(path)?)?;
seg.read_all(b"term", |v| { /* zero-copy borrow into the mapping */ })?;
```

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

The same segment in a browser, over ranged HTTP from a Web Worker:

```js
import { openCached } from "./supdb.mjs";
import { CachedBytes, httpRangeFetcher } from "./cache.mjs";

const cache = await CachedBytes.open({
  name: "day",                          // sparse pages persist in OPFS under this name
  fetcher: httpRangeFetcher(url),
  budgetBytes: 32 << 20,
});
const reader = await openCached(wasm, cache);
const key = new TextEncoder().encode("term");
await reader.ensure([key]);             // fetch the ranges the read will touch
const values = reader.lookup(key);      // then read synchronously, with no miss
```

`web/README.md` covers the three byte sources -- memory, OPFS, and a
budgeted page cache over HTTP or S3 -- and why the reader has to run in a
Worker.

A segment published encrypted, and read at the plain file's speed:

```rust
use supdb::crypt::{self, EncryptOptions, Encrypted};
use supdb::{Blob, MmapBytes};

// `key` is your cipher behind `supdb::crypt::Aead`: supdb ships none.
// `examples/crypt.rs` is the adapter for AES-256-GCM.
let mut out = std::fs::File::create("./day.sup.enc")?;
crypt::encrypt(&MmapBytes::open(path)?, &mut out, &key, &EncryptOptions::default())?;

let stored = MmapBytes::open(std::path::Path::new("./day.sup.enc"))?;
let seg = Blob::open(Encrypted::open(stored, key)?)?;   // a wrong key fails here
seg.read_all(b"term", |v| { /* a borrow, as from the plain file */ })?;
```

```js
import { decryptingFetcher, importKey } from "./crypt.mjs";

const cache = await CachedBytes.open({
  name: "day",
  fetcher: decryptingFetcher(httpRangeFetcher(url), await importKey(rawAesKey)),
  budgetBytes: 32 << 20,
});
```

A reader decrypts each part of the file once, the first time a read touches
it, keeps it, and lends it from then on as a mapping lends: after that first
touch a read costs what it costs on the plain file. The first touch runs at
your cipher's speed, so the cipher matters; `cargo run --release --example
crypt_cost` prints its rate and every read's cost beside the plain read's.
What a reader keeps is memory the size of what it has read
(`ReadOptions::keep_bytes` bounds it, down to nothing for a file larger than
memory, where each read decrypts what it touches). In the browser the
decryption happens once, at the fetch, costs no extra round trip, and the
cache holds plaintext.

The envelope hides the file's bytes and refuses any change to them: a byte
altered, a part moved or taken from another file, a file cut short. Written
with `crypt::encrypt_for` and a name of yours for the object (its path, its
URL), it opens only where the reader names the same one
(`Encrypted::open_for`, and `{ context }` in the browser), so another
object's envelope under the same key is refused in its place; written with
none, any envelope under the key reads as the object. It does not hide the
file's length, and an older envelope of the same name served whole in place
of a newer one is still a valid envelope. It covers a finished file; a live
store takes a key in one of two other ways, below. The `supdb::crypt` module
docs have the layout and how many files one key should be used for.

A live store is kept under a key one of two ways, and `Options::encryption`
says which: `Encryption::None`, the default, `Encryption::Kernel` or
`Encryption::Cipher`. Under the kernel's:

```rust
use supdb::{Db, DirKey, Encryption, Options};

let opts = Options {
    encryption: Encryption::Kernel(DirKey::new(key_bytes)),   // 32 bytes, yours to keep
    ..Options::default()
};
let mut db = Db::create(std::path::Path::new("./store"), opts)?;
```

The kernel encrypts the store's directory (Linux's file encryption): every
file the store writes is ciphertext on the device and plaintext in the page
cache, so the store reads exactly as it does without a key, by borrowing
from its files' mappings. `create` encrypts the directory before it writes
anything and refuses where it cannot, so a store given a key never writes
plaintext; `open` refuses a directory that is not under the key it was
given. It needs a filesystem with the feature (ext4 or f2fs with `encrypt`
on) and protects the device: file contents and names, not sizes, and not
against whoever can read the files while the kernel holds the key
(`supdb::dirkey::lock` gives it up). The `supdb::dirkey` module docs have
the rest.

Under a cipher you supply:

```rust
use supdb::{Db, Encryption, Options, StoreCipher};

// `Gcm` is your cipher behind `supdb::crypt::Aead`, as for an envelope:
// once under your key, and as the constructor of one from a key the store
// draws. `cache_bytes` is the plaintext the store may hold in memory.
let cipher = StoreCipher::new(Gcm::new(&my_key), Gcm::new)
    .key_id(1)
    .cache_bytes(4 << 30);
let opts = Options {
    encryption: Encryption::Cipher(cipher),
    ..Options::default()
};
let mut db = Db::create(std::path::Path::new("./store"), opts)?;
```

Everything the store writes to its directory is sealed and authenticated:
the segments, the log and the manifest. What that hides is the store's
contents, not its files' names or their sizes; a segment's file goes under
a name of the store's own making, where a plain store's carries the first
bytes of keys. Your cipher wraps one key, the
store's own, at `create` and unwraps it at each `open`, so your key can be
slow to reach or kept elsewhere: it is a `supdb::crypt::KeyWrap`, which
any `Aead` is, and which a key service implements with a wrap of its own
form. A wrap or unwrap your service fails is the `create`'s, `open`'s or
`cipher_rewrap`'s error, naming the step, with the directory as found. The
store draws a key for each file and makes their ciphers with your
constructor. It needs no filesystem feature and no
privilege. `open` refuses a store that
is not under the cipher it was given, and a store under a cipher is refused
where none is given. `supdb::cipher_key_id` reads back the `key_id` of a
directory without the key, and `supdb::cipher_rewrap` hands a store from
one of your keys to another by rewriting that one wrapped key. That is not
a revocation: the store's own key does not change, so whoever holds the old
key and an earlier copy of the marker (a backup, a snapshot) can still read
the store, what it writes later included.

The cipher is in your process, so the kernel's page cache cannot hold the
store's plaintext, and the store keeps a cache of its own: a chunk of a
file is decrypted where it is first read, borrowed from in place as a
plain store borrows from the page cache, and given back once the cache is
past `cache_bytes` and the chunk has not been read lately. A store runs in
the cache it is given whatever its size, at the rate of its misses, and an
`open` decrypts what an open reads of each file, not the store. Unset, the
cache follows the room: the memory the process may use, less what the
process itself holds and a margin, read again as the store runs. What the
store holds in plaintext is memory the kernel cannot take back, as it can
take back a plain store's page cache, so the store gives way itself as the
process grows. A size you set is held whatever the process does beside it,
except while one read holds more than it: what a read is lent stays until
the read ends or rests, and a key's values are read in one piece, so a key
whose values outrun the cache holds it past its size for that read.
A file being written is in memory whole until it is sealed into the
directory, so beside the cache the store holds what it has in flight, a
seal's or a merge's output (`Options::seal_bytes`, `partition_bytes`). The
store's own work waits for a cache that has run past its budget, and a read
of yours waits only for one further past it. What the cache does not count is what any store holds
in the process: its unsealed writes and the block cache, which has a bound
of its own (`Options::scan_cache_bytes`).

The store's keys, and the ciphers made of them, yours included, are held
in memory left out of a core file and locked out of swap, and zeroed where
they are dropped (`tests/keydump.rs` reads a running store's memory and its
core file for them). Your cipher keeps its key in its own value, or wipes
it where it put it (`supdb::crypt::Aead`). Where the platform refuses the
lock (`RLIMIT_MEMLOCK`), the store goes on and counts it
(`CipherCounts::secret_unlocked`). What the store holds decrypted -- its
cache, a run being written, a merge's stream, the log as an open replays
it -- is left out of a core file on Linux and is not locked: the kernel may
write it to swap, which is the machine's to encrypt or turn off. What you
copy out, and the writes the store has not sealed, are your process's heap
as any store's are.

A file's bytes are checked where they are decrypted. What a change to the
directory made without the key does, each held by the test named
(`tests/cipher.rs`, or the `vault` module's own):

- a byte changed in the marker: the `open` is refused
  (`the_marker_refuses_what_is_not_the_store`);
- a byte changed in a segment or its ordered index: the read that first
  wants it answers with an error, and so does every read and every write
  after it; one
  changed in a form file takes that form out of service and the store reads
  the segment instead (`a_changed_byte_is_refused_or_is_where_the_log_ends`,
  `a_changed_byte_in_a_form_file_takes_the_form_out_of_service_and_not_the_store`);
- a segment's ordered index, or another segment's envelope, put under a
  segment's name: its first chunk fails its check; a segment put under its
  index's name fails there, and the index is made again from the segment
  (`a_file_in_another_kinds_place_fails_its_check`);
- a byte changed in the newer manifest slot: the `open` takes the older
  slot, as after a torn write, and opens as the state it names, or is
  refused where the log no longer reaches back to it
  (`a_fall_back_under_a_cipher_past_a_slot_whose_log_retired_is_refused`);
- a byte changed in a log record: the `open` is refused where a page's
  header names the commit, and otherwise -- the last commit synced -- the
  log ends before that record, as at a torn write, and the store opens as
  a state it acknowledged, or, under a mark past it, is refused
  (`damage_to_a_paged_log_is_refused_where_a_header_names_it_under_a_cipher`,
  `a_changed_byte_is_refused_or_is_where_the_log_ends`);
- a byte changed in a log file's header: the `open` is refused, the
  directory as found; a header the store wrote for another file, which a
  crash at a rotation leaves, reads as a log with nothing in it
  (`a_changed_byte_in_a_logs_header_is_refused`,
  `a_loose_log_chained_in_place_opens_either_side_of_the_write`);
- a log file put back from a history the store left behind after a cut of
  it, where a later log file holds records at the sequences it holds past
  the manifest: the `open` is refused, the directory as found
  (`a_retired_log_put_back_from_another_history_is_refused`);
- a log file put back from such a history where nothing after it holds
  its sequences: each log file's header holds the tag of the last record
  sealed before it, bound to its key, and a slot names that of the log
  file it hands on to, so the `open` is refused
  (`a_log_file_from_another_history_after_a_cut_is_refused`,
  `a_log_file_from_another_history_behind_its_own_is_refused`);
- with a mark you hold (below), another store under the same key put in
  this one's place, and the store taken back to a copy from before the
  mark, or its log cut at a record's end past it: the `open` is refused,
  the directory as found
  (`a_store_behind_the_mark_or_another_store_is_refused`).

A store remembers nothing that says a newer copy of it existed, so you
hold that outside it. `Db::cipher_mark` gives the store's id and the
sequence below which every commit was durable when the last `sync`,
`flush` or commit the policy synced returned; it never names a commit a
crash can take. `CipherMark::to_bytes` keeps it, and
`StoreCipher::expect` gives it back to `open`. `supdb::cipher_store_id`
reads the id without the key.

What is not detected:

- without a mark, the store taken back to an earlier state of itself: the
  directory put back from an older copy, or the log cut at a record's end.
  A log page's header names what was durable under a checksum anyone can
  compute, so rewriting one gains nothing such a cut does not;
- with a mark, a store run on from an earlier copy of itself while it was
  opened without the mark: two histories of one store, either of which
  can stand past the mark;
- a copy of a running process resumed twice from one snapshot of a
  virtual machine: on Linux 6.11 and later, whose vDSO gives each log
  record's nonce eight bytes of the kernel's generator, two copies repeat
  a nonce only where those bytes agree too, and in the moment before the
  kernel handles the hypervisor's word of the copy (vmgenid), which a
  hypervisor that maps its clock page (`/dev/vmclock0`) closes. On an
  older kernel with no clock page, the two copies can seal under each
  other's nonces under the key of the log file live at the snapshot and
  under no other key; and where the hypervisor gives no word of the copy
  at all, the salts and keys the two copies draw next can repeat too.

A store made by v0.1.0 opens, and its marker is written anew at that open,
after which v0.1.0 refuses it by the marker's version. A build refuses a
marker of a version it does not read, by name, before it touches anything.
An envelope names its version the same way, and is refused the same way.

What it costs beside the cipher: an ordered load is written to the log as
well as to its segment, and it is Linux only. Every option a store in the
clear runs with, a store under a cipher runs with, the compact form's
controller under `ZPages::Auto` among them; `ZPages::Always` builds the
compact form there as anywhere, in either of its layouts. One mechanism
that reads a file as its mapping lies does not act under a cipher: the
copy of the ordered index's heads is not made. And `Db::checkpoint` is
refused, under a cipher as under `Encryption::Kernel`, before it touches
the store or the destination. `Db::cipher_counts` says what
the cache holds, has decrypted and has given back. `cargo run --release
--example cipher_store` has the adapter and opens a store under a cache
smaller than it, and the `supdb::db::vault` module docs have the layout,
the keys and what is and is not refused.

Which of the two a store wants: `Encryption::Kernel` keeps the kernel's
page cache and every read path as it is, on ext4 or f2fs with `encrypt`
on; it does not authenticate, and the files read as plaintext to whatever
can read them while the kernel holds the key. `Encryption::Cipher` goes
wherever Linux does, authenticates, leaves files that are ciphertext
wherever they are copied, and reads through a cache you size. It is one or
the other: a store under both would encrypt every byte twice for nothing,
so the option takes one, and a store kept one way is refused when it is
opened the other.

## Building

```sh
sh scripts/deps.sh             # the pinned toolchain and what else the checks need, where missing
cargo build --release
cargo test --profile checked  # the release profile with overflow checks and debug assertions on
sh scripts/check.sh            # build, test, stride, onefile, lint, wasm, ships, bench, lists -- the default set
sh scripts/check.sh quick      # the change paired against its base over the quick row, on an otherwise idle machine
sh scripts/check.sh fscrypt    # a store under a key, on a filesystem scripts/fscrypt.sh makes
sh scripts/check.sh cost       # what a store in the clear pays an operation, against the base
sh scripts/check.sh cross-arm  # the library's tests for aarch64, under qemu-user
sh scripts/check.sh msrv       # the crates built with the manifests' rust-version
sh scripts/check.sh machine    # the suite's machine capture, on an Apple Silicon host
sh web/build.sh                # the browser module
```

## Documentation

| where | what |
|---|---|
| `bench/DESIGN.md` | the benchmark suite: workloads, arms, the ladder, the gate, the figures, and the quantities the design is willing to lose |
| `docs/design.md` | what the store is and why it is shaped as it is, at a sitting's length |
| `docs/glossary.md` | the words the code, the tests and the errors share, each defined once |
| `docs/engine.md` | the measurements each decision of the design cites, in the order they were taken |
| `docs/index-theory.md` | the index layout, and what theory predicts that measurement does not show |
| `web/README.md` | the browser reader |
| `ROADMAP.md` | what the engine and the suite still need |

## Status

A prototype. A store records its format version in its manifest: 4 for a
store of files and 5 for a store kept in one file (`supdb::STORE_FORMAT`).
[`docs/layout.md`](docs/layout.md) gives every file of both to the byte.
This release also opens a store of version 2, which v0.1.0 wrote, or 3, a
v0.1.0 store kept in one file, and rewrites both of its manifest slots in
this release's version at open, so a release before this one then refuses
the store. A store of any other version, older or newer, is refused at
open with an error that names its version and the versions this release
reads, before anything in its directory is swept, replayed or written.
Each file also carries a magic that moves whenever an older reader would
misread it, so a reader refuses the file rather than serving wrong bytes.

A store is open in one place at a time. A second open, from another process
or from the same one, fails at once while the first holds the store's
`LOCK`, and the lock goes with the process that holds it. A close gives it
up at once, whether or not a child the process forked still holds a copy of
its descriptors.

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

## License

MIT. See `LICENSE`.
