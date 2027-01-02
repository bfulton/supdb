# Encryption

Supdb keeps data under a key in three ways, and ships no cipher: the kernel
or the caller supplies it. [The usage guide](rust.md) covers everything else.

| | a published segment | a live store, `Encryption::Kernel` | a live store, `Encryption::Cipher` |
|---|---|---|---|
| encrypts | one finished file, in an envelope | the store's directory, by Linux's file encryption | every file of the store, by a cipher of yours |
| authenticates | yes | no | yes |
| hides file names | the name is yours | yes | those that would show keys |
| hides file sizes | no | no | no |
| plaintext in memory | what a reader has read, bounded by `ReadOptions::keep_bytes` | the kernel's page cache | a cache the store bounds |
| a copy of the files | stays ciphertext | is plaintext while the kernel holds the key | stays ciphertext |
| needs | nothing | Linux, and ext4 or f2fs with `encrypt` on | Linux, and the `cipher` feature |

A live store takes one of the last two, and is refused when it is opened the
other way.

## An encrypted segment

A segment published encrypted, and read at the plain file's speed:

```rust,no_run
use supdb::crypt::{self, Aead, EncryptOptions, Encrypted};
use supdb::{Blob, MmapBytes};

fn publish(path: &std::path::Path, key: impl Aead) -> supdb::Result<()> {
    // `key` is your cipher behind `supdb::crypt::Aead`: supdb ships none.
    // `examples/crypt.rs` is the adapter for AES-256-GCM.
    let mut out = std::fs::File::create("./day.sup.enc")?;
    // Safety: neither file is cut short or written while it is mapped.
    let plain = unsafe { MmapBytes::open(path) }?;
    crypt::encrypt(&plain, &mut out, &key, &EncryptOptions::default())?;

    let stored = unsafe { MmapBytes::open(std::path::Path::new("./day.sup.enc")) }?;
    let seg = Blob::open(Encrypted::open(stored, key)?)?;   // a wrong key fails here
    seg.read_all(b"term", |v| { /* a borrow, as from the plain file */ })?;
    Ok(())
}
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
with `crypt::encrypt_for` and a name of yours for the object, its path or its
URL, it opens only where the reader gives the same name (`Encrypted::open_for`,
or `{ context }` in the browser). Written without one, any envelope under the
key opens in the object's place. It does not hide the
file's length, and an older envelope of the same name served whole in place
of a newer one is still a valid envelope. It covers a finished file; a live
store takes a key in one of two other ways, below. The `supdb::crypt` module
docs have the layout and how many files one key should be used for.

## An encrypted store

`Options::encryption` says how: `Encryption::None`, the default,
`Encryption::Kernel` or `Encryption::Cipher`.

### Backing up an encrypted store

`Db::checkpoint` is refused under either encryption. Close the store and copy
its whole directory. Restore the copy into [a new or emptied
directory](rust.md#checkpoints).

- **Under a cipher** the copy is ciphertext. It needs every file, the marker
  `supdb.cipher` among them, and opens as the store did when it was copied:
  under the key that was yours then, whatever `cipher_rewrap` has done to the
  original since. Keep that key for as long as the copy. A
  [mark](#a-mark-you-hold) opens it only if it was taken no later than the copy.
- **Under the kernel's encryption** a copy is plaintext, since files are read
  through the key, and it opens with `Encryption::None`. Keep it on storage that
  is encrypted itself.

### Under the kernel's encryption

```rust,no_run
use supdb::{Db, DirKey, Encryption, Options};

fn create(key_bytes: [u8; 32]) -> supdb::Result<Db> {
    let opts = Options {
        encryption: Encryption::Kernel(DirKey::new(key_bytes)),   // 32 bytes, yours to keep
        ..Options::default()
    };
    Db::create(std::path::Path::new("./store"), opts)
}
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
(`supdb::dirkey::lock` gives it up, and nothing else does: not the store's
close, nor a refused `create` or `open`): on a machine others use, close the
directory to them as well
([who can read a store's files](rust.md#who-can-read-a-stores-files)). For as
long as the kernel holds the key, the directory also opens with
`Encryption::None`. The `supdb::dirkey` module docs have the rest.

### Under a cipher you supply

It needs the crate's `cipher` feature:

```toml
[dependencies]
supdb = { git = "https://github.com/bfulton/supdb", features = ["cipher"] }
```

```rust,no_run
use supdb::crypt::Aead;
use supdb::{Db, Encryption, Options, StoreCipher};

fn create<A>(my_key: [u8; 32], gcm: fn(&[u8; 32]) -> A) -> supdb::Result<Db>
where
    A: Aead + Send + Sync + 'static,
{
    // `gcm` makes your cipher from a key, as for an envelope: called here with
    // your key, and by the store with each key it draws. `cache_bytes` is the
    // plaintext the store may hold in memory.
    let cipher = StoreCipher::new(gcm(&my_key), gcm)
        .key_id(1)
        .cache_bytes(4 << 30);
    let opts = Options {
        encryption: Encryption::Cipher(cipher),
        ..Options::default()
    };
    Db::create(std::path::Path::new("./store"), opts)
}
```

The segments and what is built from them, the log's records and the manifest are
sealed and authenticated. The headers of the log's pages, under a checksum
anyone can compute, and the empty mark `dir-lost` are neither. A segment's name
in the clear would carry the first bytes of keys, so a segment, its ordered
index and its form file go under a token instead. The log, the manifest's slots,
the lock and the marker (`supdb.cipher`) keep their names, so a listing shows
how many files there are, their sizes and how far the log has rotated. The log's
page headers show how many records the store has taken, its records the size of
each commit, a manifest slot how many times one was published, and the marker
the store's id and the `key_id`. A form file may hold the records compressed, so
its size beside the segment's can show how well they compress, and with that
something of their contents to whoever can add records and watch the sizes.

**Keys.** Your cipher wraps one key, the store's own, at `create` and
unwraps it at each `open`, so your key can be slow to reach or kept
elsewhere: it is a `supdb::crypt::KeyWrap`, which any `Aead` is, and which a
key service implements with a wrap of its own form. A wrap or unwrap your
service fails is the `create`'s, `open`'s or `cipher_rewrap`'s error, naming
the step, with the directory as found. The store draws a key for each segment,
which seals the segment's ordered index and form file too, and one for each log
file, and makes their ciphers with your constructor. It derives the key of each
wrap and of each manifest slot by HKDF-SHA-256, from code of the crate's own:
the library links no cryptographic crate.

**The kernel.** The store needs no filesystem feature and no privilege. It does
need a kernel that takes back the pages of a memory file (`madvise` with
`MADV_REMOVE`, which a sandbox may refuse): where it does not, `create` and
`open` are refused, a store v0.1.0 opened there included.

`open` refuses a store that is not under the cipher it was given, and a
store under a cipher is refused where none is given. `supdb::cipher_key_id`
reads back the `key_id` of a directory without the key.

**Changing your key.** `supdb::cipher_rewrap` hands a store from one of your
keys to another by rewriting that one wrapped key. That is not a revocation:
the store's own key does not change, so whoever holds the old key and an
earlier copy of the marker (a backup, a snapshot) can still read the store,
what it writes later included. It runs beside an open store too, but a store
v0.1.0 made and no later release has opened has to be closed first. The marker's
writers take turns by a lock on the store's directory (`flock`), which whoever
can read the directory can take: a rewrap that finds it held for some seconds
answers an error, with the marker as it was.

**The cache.** The cipher is in your process, so the kernel's page cache cannot
hold the store's plaintext, and the store keeps a cache of its own: a chunk of a
file is decrypted where it is first read, borrowed from in place as a plain
store borrows from the page cache, and given back once the cache is past
`cache_bytes` and the chunk has not been read lately. A store runs in the cache
it is given whatever its size, at the rate of its misses, and an `open` decrypts
what an open reads of each file, not the store. Unset, the cache follows the
room: the memory the process may use, less what the process itself holds and a
margin, read again as the store runs. What the store holds in plaintext is
memory the kernel cannot take back, as it can take back a plain store's page
cache, so the store gives way itself as the process grows. Where you state the
memory (`Options::memory_budget`), the cache is what that leaves beside the
unsealed writes and the block cache's share. What it holds is counted in whole
pages of memory, so a chunk of 4,080 bytes read far from any other counts as the
two pages it lies in. A size you set is held whatever the process does beside
it, except while one read holds more than it: what a read is lent stays until
the read ends or rests, and a key's values are read in one piece, so a key whose
values outrun the cache holds it past its size for that read. A scan or a cursor
made outside any other read rests by the bytes of the records it passes, deleted
ones among them: four mebibytes between two rests, or eight where its keys are
so few that no key section is read to tell, and at the least one key. A file
being written is in memory whole until it is sealed into the directory, so
beside the cache the store holds what it has in flight, a seal's or a merge's
output (`Options::seal_bytes`, `partition_bytes`). The store's own work waits
for a cache that has run past its budget, and a read of yours waits only for one
further past it; while a commit waits for a merge to make room for it, it is the
other way round. What the cache does not count is what any store holds in the
process: its unsealed writes and the [block
cache](glossary.md#the-standard-terms), merged results of scans, which has a
budget of its own (`Options::scan_cache_bytes`).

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

#### What a change to the directory does

A file's bytes are checked where they are decrypted. This is what a change made
to the directory without the key does. A refused `open` leaves the directory as
found. Each row is held by the tests it names, of `tests/cipher.rs`,
`tests/durable.rs`, `tests/refused.rs` or the `vault` module.

| What is changed | What the store does | Test |
|---|---|---|
| a byte of the marker | the `open` is refused | `the_marker_refuses_what_is_not_the_store` |
| a byte of a segment's envelope header | the `open` is refused | `a_changed_version_word_in_a_stores_envelope_is_damage` |
| a byte of a segment's or ordered index's chunk | the read that first wants it is an error, and so is every read after it, and every call that is to make a write durable; where the `open` itself reads an index's chunk, the index is made again from the segment | `a_changed_byte_is_refused_or_is_where_the_log_ends` |
| a byte of a segment a merge wrote, where a crash left the merge's inputs beside it | the `open` is refused, and the inputs stay: it reads the segment whole before it removes them. Not under `KeyCheck::Never`, where they go unread | `an_open_removes_no_merges_input_before_its_output_has_read` |
| a byte of a form file | the form goes out of service, and reads go to the segment | `a_changed_byte_in_a_form_file_takes_the_form_out_of_service_and_not_the_store` |
| an index, or another segment, put under a segment's name | its first chunk fails its check | `a_file_in_another_kinds_place_fails_its_check` |
| a segment put under its index's name | the check fails, and the index is made again | `a_file_in_another_kinds_place_fails_its_check` |
| a byte of the newer manifest slot | the `open` takes the older slot, as after a torn write, or is refused where [a file it needs is gone](rust.md#damage) | `a_fall_back_under_a_cipher_past_a_slot_whose_log_retired_is_refused` |
| a slot's version byte, raised | the `open` is refused, as of a newer release's store | `a_sealed_manifest_of_a_newer_layout_is_refused_and_not_taken_for_torn` |
| a byte of a log record the newest slot covers | nothing: the slot says the place in the log where what it covers ends, and the `open` reads no record before it | `a_sealed_log_with_a_covered_record_changed_opens_whole` |
| a byte of a log record past that, which a page's header names as durable | the `open` is refused | `damage_to_a_paged_log_is_refused_where_a_header_names_it_under_a_cipher` |
| a byte of a log record no header names yet | the log ends before it, as at a torn write, or the `open` is refused where a mark names more | `a_changed_byte_is_refused_or_is_where_the_log_ends` |
| a byte of the header of a log file at the slot's place or after it | the `open` is refused | `a_changed_byte_in_a_logs_header_is_refused` |
| a log file from a history the store left behind | the `open` is refused: each record's tag covers the one before it, a file's header holds the tag of the last record before the file, and a slot the tag of the record its place in the log stands behind. A file from before that place is not read, and [two kinds](#what-is-not-detected) are not told from the store's own | `a_log_file_from_another_history_after_a_cut_is_refused`, `a_log_file_from_another_history_behind_its_own_is_refused`, `a_log_file_of_another_history_whose_records_are_covered_is_refused`, `a_retired_log_put_back_from_another_history_is_not_read` |
| the older manifest slot, and the files it lists, put there from a history the store left behind | the `open` takes the newest slot and reads the files that one lists | `a_slot_of_another_history_lends_no_file_to_the_one_taken` |
| the empty file `dir-lost` put there, which is in the clear with no tag and says a sync of the directory failed | the next `open` makes the names of the logs, the runs, the slots and the segments a slot does not know durable anew, syncs the directory, and answers as it would have | `a_directory_sync_whose_failure_was_kept_is_made_by_the_next_open` |
| with [a mark you hold](#a-mark-you-hold): the store replaced by another under the same key, or taken back to before the mark, or its log cut before it | the `open` is refused | `a_store_behind_the_mark_or_another_store_is_refused` |

Where an error names a file whose name ends in `.o`, that file is an ordered
index and holds no record of its own: with the store closed, move it aside, and
the next open makes it again from the segment, as each open does until a flush of
new writes puts its file back
(`a_damaged_index_moved_aside_is_made_again_and_a_segment_never`). The same name
without `.o` is the segment, the records themselves, and is never to be moved:
without it the `open` is refused.

A log header the store wrote for another file, which a crash at a rotation
leaves, reads as a log with nothing in it
(`a_loose_log_chained_in_place_opens_either_side_of_the_write`).

#### A mark you hold

A store remembers nothing that says a newer copy of it existed, so you
hold that outside it. `Db::cipher_mark` gives the store's id and the
sequence below which every commit was durable when the last `sync`,
`flush` or commit the policy synced returned; it never names a commit a
crash can take. A mark says nothing of a sync after it, so take one after
every sync you rely on and keep the newest. `CipherMark::to_bytes` keeps it, and
`StoreCipher::expect` gives it back to `open`. `supdb::cipher_store_id`
reads the id without the key.

#### What is not detected

- without a mark, another store under the same key put in this one's place, or
  the store taken back to an earlier state of itself: the directory put back
  from an older copy, or the log cut at a record's end.
  A log page's header names what was durable under a checksum anyone can
  compute, so rewriting one gains nothing such a cut does not;
- a log file of another history of the store, in two cases, and the store then
  opens with commits of both:
  - under `SyncPolicy::Explicit` and `SyncPolicy::Unlogged`, where a flush covers
    commits that never went to the log, and the other history's file goes on from
    the last record that did;
  - in a store 0.1.0 made, until its log goes on to a file this release begins:
    the records of 0.1.0's log files do not hold the tag of the one before;
- with a mark, another history of the same store. A mark names a store and a
  sequence, not which history reached it. Where the store went on from an
  earlier state of itself (an older copy, or a crash or a cut that took commits
  no sync had covered), any copy of the history it left that stands past the
  mark opens under it. A mark taken after every sync, the newest kept, narrows
  that to the copies past the newest sync, and does not close it;
- a virtual machine's snapshot resumed twice while the store runs: the two
  copies may then encrypt different records under one nonce.
  - On Linux 6.11 or later each log record's nonce takes eight bytes from the
    kernel's generator, so two copies repeat one only if those bytes agree, or
    in the moment before the kernel hears of the copy (vmgenid). The
    hypervisor's clock page (`/dev/vmclock0`) does not close that moment: the
    store draws again where the page moves, from the same generator.
  - On an older kernel with no clock page the copies can repeat nonces under the
    key of the log file live at the snapshot, and under no other.
  - Until the kernel hears of the copy, or where the hypervisor gives no word of
    it, the salts and keys drawn next can repeat too.

#### Versions

A store made by v0.1.0 opens, and its marker is written anew at that open,
after which v0.1.0 refuses it, as "not the marker of a store under a cipher":
the marker's length moved, and v0.1.0 reads that first. This build refuses a
marker of a version it does not read, by name, before it touches anything.
An encrypted segment's envelope names its version and is refused the same way;
in a store's own envelope another version is a changed byte, and refused as one.

#### What it costs

Beside the cipher's own time, an ordered load is written to the log as well as
to its segment, and the copy of the ordered index's heads is not made.
`Options::key_check` checks nothing apart, since each chunk is authenticated as
it is decrypted. `KeyCheck::AtFirstRead` still spares an `open` the walk of each
level-0 piece's keys, whose filter it takes from the piece's index.
`Db::checkpoint` is refused, as it is under `Encryption::Kernel`, before it
touches the store or the destination. `Db::cipher_counts` says what the cache
holds, has decrypted and has given back.

`cargo run --release --features cipher --example cipher_store` has the adapter
and opens a store under a cache smaller than it. The `supdb::db::vault` module
docs have the layout, the keys, and what is and is not refused.
