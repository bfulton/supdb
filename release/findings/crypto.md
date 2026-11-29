# Encryption audit: supdb at C0 = b3a043dc

This is a read-only audit. It covers `supdb::crypt` (`src/crypt.rs`, `web/crypt.mjs`), `Encryption::Cipher` (`src/db/vault.rs`, `src/db/pager.rs`) and `Encryption::Kernel` (`src/db/dirkey.rs`), with their tests and examples. Nothing was compiled or run. The checkout's HEAD is `dd5dbbbc`; it differs from C0 only under `release/`, which `git diff --stat` confirmed.

**Summary.** I found no high-severity issue. I found no path where two plaintexts are sealed under one (key, nonce) in normal operation, no path where unverified plaintext is handed out, and no path where the store writes plaintext to its directory under `Cipher`. The four medium findings are at the edges:

- the finished-file envelope's nonce is made from only 8 of its 16 id bytes, and `encrypt_with_id` is public;
- an envelope is not bound to which object it is;
- `cipher_rewrap` is not a revocation;
- the README overstates what tampering is refused.

## Findings

| sev | finding | where | reproduction or argument | proposed fix |
|---|---|---|---|---|
| **medium** | **A finished-file nonce uses only `id[..8]`, but the API and docs speak of the whole 16-byte id.** The nonce is `id[..8] \|\| chunk index`. Two envelopes under one key whose ids share their first 8 bytes repeat every chunk-index nonce. Under AES-GCM, one repeat gives away the XOR of the two plaintexts and the GHASH key H. With H, an attacker can forge any chunk of any envelope under that key for which they have seen one valid tag. `encrypt_with_id` is public and says only that "an id must never be used for two objects under one key". `encrypt` exists only under `#[cfg(unix)]`, so on Windows `encrypt_with_id` is the only writer. | `src/crypt.rs` `Header::nonce` (l.344-350), `encrypt_with_id` (l.391-431) and its doc (l.391-395), `#[cfg(unix)] encrypt` (l.378); `web/crypt.mjs` `openChunk` (l.117-119) | A caller that writes versions of one object as `id = object_no(8 bytes) \|\| version(8 bytes)` gets `id[..8]` equal for every version. All chunk nonces then repeat across versions. This is the natural reading of "names the object by its version" (l.55-57). | Make all 16 bytes count: derive a per-envelope subkey from the full id (a KDF hook on `Aead`, or an `Aead` constructor taking the id), or at least fold the whole id into the 8-byte prefix with a hash. Document that `id[..8]` must be unique (random) per key. Make `encrypt` portable, for example through the `getrandom` crate. Consider marking `encrypt_with_id` `#[doc(hidden)]` or giving it a name that warns. |
| **medium** | **An envelope authenticates its own bytes, not which object it is.** The AAD is the 48-byte header and nothing the caller supplies. Any envelope under the same key, a *different* object as well as an older version of this one, opens as a valid object at any name. Neither `Encrypted::open`, `decrypt` nor `decryptingFetcher` takes an expected id or context. The crate docs and the README describe the gap only as "an older envelope served whole in place of a newer one". | `src/crypt.rs` l.44-57, `Encrypted::open_with` (l.838-856), `decrypt` (l.477); `web/crypt.mjs` `decryptingFetcher`; `README.md` l.233-236 | A CDN or bucket attacker swaps object B's bytes in at object A's URL. Both are under one key, as the docs recommend for up to about 90k objects. The reader verifies every tag and serves B's data as A's. The same holds in the browser. | Add caller-supplied associated data (for example `EncryptOptions::context` / `open_with(.., expect_ctx)`, put into every chunk's AAD), or at least an `expected_id` check. Until then, the docs should say "any envelope under the same key, of any object" and tell callers to check `header().id()` against what they expect. |
| **medium** | **`cipher_rewrap` does not rotate the key that protects the data, and its doc overclaims.** `rewrap` re-wraps the store key and rewrites the 100-byte marker. The store key itself never changes, and it wraps every per-file key: in each manifest slot and in each log header, for files written before and *after* the rewrap. Anyone holding `from` and **any** earlier copy of the marker (a backup, a snapshot, the freed blocks of the old marker or of `supdb.cipher.tmp`, a filesystem journal) recovers the store key. That gives them every file written after the rotation. The doc says "from then on `from` opens nothing". Separately, the store has no forward secrecy: with the store key, deleted segments whose wrapped keys survive in old slots or freed blocks can be decrypted. | `src/db/vault.rs` `rewrap` (l.526-552), `write_marker` (l.556-570); `README.md` l.293-294 | Argument: the marker AAD binds only magic, version, key_id and store id. `unseal(from.master, old_marker)` therefore yields the same `Key` that `Vault.store` uses today. | Say plainly that rewrap moves the store to a new caller key and does not revoke the old one against anyone who has seen the marker. For revocation, add a real re-key: draw a new store key, re-wrap the file keys into a new slot, and rotate the log. Existing files stay readable to the old store key unless they are re-encrypted, so say that too. |
| **medium** | **The README misstates which tampering is refused.** It says "A byte changed in the marker, a manifest or a file's header is refused at the `open`". In fact a changed byte in the newest manifest slot makes the open fall back to the other slot: it opens, or refuses only where that slot's log or files are gone. A changed byte in a sealed log *header* drops the whole file's records without an error, not just the tail (see the two low rows on the log header). The tests themselves count "earlier" states as an accepted outcome of a changed byte. The precise set of states an attacker with write access but no key can substitute is given after the table. | `README.md` l.316-321; `src/db/vault.rs` l.102-126; `tests/cipher.rs` `a_changed_byte_is_refused_or_is_where_the_log_ends` (l.1080) | Flip one byte in `wal-<newest>` at offsets 7..67 (the wrapped key). Under the default `recycle_wal: true` the open reads the file as empty and answers without its acknowledged commits. | Restate the README in the vault docs' terms ("what a changed byte can do is what a crash can do... or the log cut"), and list the substitutable states. |
| low | **The sealed log header's kind byte is not authenticated.** `WAL_CHAINED`, `WAL_LOOSE` and `WAL_LOOSE_RUN` sit in the clear at byte 7. Neither the wrap AAD (`"log\0"\|\|id`) nor any record's AAD (id, offset, len) covers it. Replay uses it to decide whether a sequence gap is a refusal ("a record lost") or the log's end. | `src/db.rs` `Wal::begin` (l.9374-9384), `Wal::resume` (l.9391-9407), `wal_kind_named` (l.9069), `replay_frames` loose rule (l.10431-10452); `vault.rs` `log_aad` (l.2632) | Cut a non-last log file at a record boundary. The open refuses at the next file's chained header. Change that header's byte 7 to `6` and the open succeeds silently at the cut. This stays within "the log cut at a record's end", but it makes the chain's detection worthless against an attacker. | Put the kind byte into the wrap's AAD (`log_aad(id, kind)`), or into each record's AAD. |
| low | **Two header shapes read as an empty log.** First, under the default `recycle_wal`, a sealed log whose wrapped key does not unwrap under its id is "a log with nothing in it", not a refusal. Second, a log whose first 512 bytes are zero is empty under either policy. A single changed byte, or two log files' names swapped, therefore drops a whole file's acknowledged records. | `src/db.rs` `Wal::replay` l.10345 (`wal_head_lost`), l.10356-10358 (`Err(_) if recycles`) | As in the README row. | Check both shapes against the manifest (`needs_log`, the newest file's id). Where an id the manifest or the chain says must hold records reads as empty, refuse it. |
| low | **The store key's nonce budget is the store's lifetime, and fork or VM clones duplicate counter state.** `Nonces` draws 8 random bytes per open (and per `LogCipher`) plus a u32 counter. The store key never rotates (see `rewrap`), so prefix collisions follow the birthday bound over all opens ever: 2^-32 at about 92k opens, for example a store opened on every app launch. A `fork()` without exec (the Python `multiprocessing` case CLAUDE.md names), or a VM or Firecracker snapshot resumed twice, gives two processes an identical prefix and counter under the store key and the live log key. If both seal, nonces repeat with different plaintexts. | `vault.rs` `Nonces` (l.425-452), `Vault::new` (l.1311), `LogCipher::new` (l.2652-2658) | Argument (birthday bound; copied process state). | Draw a fresh per-open subkey wrapped under the store key, or keep a persistent counter in the marker or slot. Re-draw the prefix when `getpid()` changes, and on vmgenid where available. |
| low | **Segment, `.o` and `.z` envelopes share one key with no kind or token in their AAD.** All three, and every rebuild of `.z`, are under the segment's key, and the envelope AAD carries neither the kind nor the token. At the AEAD layer the attacker can exchange them, or put back an older `.z` of the same segment. Detection rests on format parsing and the form file's content identity. | `vault.rs` l.62-68, `persist_with` (l.2006-2013), `ord_envelope` (l.2126-2131), `persist_form` (l.2205-2212), `write_envelope_at` (l.1832: `EncryptOptions::default()`, key_id 0) | Rename `x-T.o` to `x-T`. The tag verifies, and the segment reader then meets an ordered index's bytes. | Put the kind (and the token) into the envelope's `key_id` field, which is in the AAD, and check it at `Back::over`. Or derive per-kind subkeys. |
| low | **Lengths are taken from headers before any tag.** `Vault::len` parses an envelope header without a tag. Its `plain_len` feeds sizing and budget decisions (about 20 call sites in `db.rs`). `Back::over` sizes the cache's view from the same unverified header. Both are later bound by the first chunk's tag, so no data is forged, but decisions are taken on unauthenticated input. | `vault.rs` `len` (l.1621-1642); `pager.rs` `Back::over` (l.1194-1220) | Argument. | Verify chunk 0 in `Back::over`, as `Encrypted::open` does, or cache the length the manifest knows. |
| low | **Key material lives in unzeroed copies.** `unseal` returns the plaintext key in a `Vec` that is dropped without zeroing: the store key at open and rewrap, and file and log keys at every `back_of`, `persist_form` and `log_resume`. The caller's `Aead` key schedules are held for each open file's life. `crypt::decrypt`'s buffers, the thread-local `SCRATCH.memo` (up to 64 KiB of plaintext per thread, kept after the reader drops) and the `Kept` anonymous mapping are not wiped. Pager memfds are shmem: they are written to swap in plaintext, and they appear in core dumps under the default `coredump_filter`. No `MADV_DONTDUMP` is set. The vault docs mention swap and core; the README and the dirkey docs do not. | `vault.rs` `unseal` (l.465-477), `unwrap` (l.1510), `open` (l.1473-1478), `rewrap` (l.541-549); `crypt.rs` `with_chunk`, `Kept`; `pager.rs` `memfile` | Argument. | Zero the `unseal` output (return `Key` directly). Set `MADV_DONTDUMP` on the pager's and `Kept`'s mappings. Clear `SCRATCH` entries on `Encrypted` drop. Document swap and core in the README. |
| low | **Key prefixes reach error messages and traces.** Under `Cipher` the engine's own file names, such as `par-<id>-<seq>-<hex lo fence>-<hex hi fence>.sup` (16-byte key prefixes), are kept out of the directory, but they appear in the cache's error strings ("`{label}: chunk {c} failed its check`"). Every operation after a poison repeats that string. They also appear in the open's refusals ("the manifest slot ... names {n}") and in the `SUPDB_PAGER_TRACE` lines. Applications that log errors therefore log key prefixes. | `pager.rs` `Back::open_chunk` (l.1240-1246), `Pager::poison`; `db.rs` `open_refusals` (l.47890-47895) | Argument. | Label under a cipher by token or ordinal, not by the engine name. |
| low | **The RNG differs between `crypt::encrypt` and the vault.** `crypt::encrypt` reads `/dev/urandom`, which on older kernels does not wait for the pool to initialise, and is `cfg(unix)` only. The vault uses `getrandom(0)`. | `crypt.rs` l.386-388 vs `vault.rs` `random` (l.400-423) | Early boot on embedded fleets sharing a publication key gives poor id uniqueness. | Use `getrandom(0)` on Linux, and the platform RNG elsewhere. |
| low | **The `Aead` contract is under-specified.** It does not require that: the implementation authenticates `aad`; it uses the given nonce verbatim (no internal or random nonce); it is a nonce-respecting AEAD with 128-bit tags; `encrypt` panics rather than returning a weak tag; the `data` constructor uses all 32 bytes; the caller's crypt key, or `master`, is not also used with another nonce scheme. AES-GCM is also not key-committing (see the open questions). | `crypt.rs` `Aead` (l.141-155); `vault.rs` `StoreCipher` (l.190-244) | Argument. | Write these requirements on the trait, and add a known-answer harness an adapter can run. `crypt-v1.bin` covers AES-GCM only. |
| low | **Examples carry literal keys without saying they are for demonstration.** `examples/cipher_store.rs` uses `[0x5a; 32]` (l.122) and `examples/crypt_cost.rs` uses `[7u8; 32]` (l.67). The docs say these adapters are what callers copy. `examples/crypt.rs decrypt` leaves `OUT.tmp` holding a verified plaintext prefix when a later chunk fails (`publish` does not remove it). `bench/src/enc.rs` l.30 does say its key is not a secret. The tests' constant keys are fine. | as listed | n/a | Add a comment such as "demonstration key: never a real one" or read the key from a file or the environment. Remove the temp file on error. |
| low | **Kernel mode: XTS, rewrites in place, and `lock`.** XTS is deterministic per (file key, offset). Manifest slots written in place, a recycled WAL (a rename keeps the inode and so its fscrypt nonce) and reused room in `store.one` let a device observer with several snapshots see which 16-byte units changed. They also let such an observer roll back sectors that then decrypt cleanly; no authentication is documented. `lock()` hands the key to the kernel for a moment in order to learn its identifier. The process's anonymous memory goes to swap in plaintext, which the dirkey docs do not mention. | `dirkey.rs` l.31-40, `lock` (l.422-429) | Argument. | Document the multi-snapshot limit and swap. Compute the v2 identifier locally (HKDF-SHA512, info `"fscrypt\0" \|\| 1`) so that `lock` does not add the key. |
| low | **Metadata leaks under `Cipher` beyond what the docs list.** The docs list file count, sizes, commit sizes and `key_id`. Also in the clear: each envelope's plaintext length, the manifest's publish `seq` in the slot header (the store's activity), log ids (the rotation count), and the `.o`/`.z` suffix per token. That suffix shows which segments have compact forms, and the controller builds, converts and releases those according to reads (the hot-raw policy, conversions), so file creation timing leaks the access pattern. In the one-file layout the offsets and growth are visible across device snapshots. | `vault.rs` l.56-87, l.121-126 | Argument. | List these in the vault docs. Consider uniform suffix-less names. |

## What an attacker can substitute

An attacker who can write the directory but has no key can make the store open, without an error, as exactly the following.

**Under `Cipher`:**

- **Any historical prefix of the store's acknowledged history, back to the older of the two slots.** The attacker can:
  - cut any log file at a record boundary, by truncating it, changing a record, zeroing its first sector, or corrupting its wrapped key under `recycle_wal`;
  - turn a later chained boundary into a log end with the kind byte;
  - damage the newest slot, so the open falls back to the older one. That open is refused where the older slot needs a retired log (`needs_log`) or names a removed file; otherwise it opens, and envelopes only the newer slot named are swept.
- **Any earlier state whose files they kept**, by putting back a whole directory, or an older slot with its envelopes, from a copy.

No state outside the store's history is reachable by a changed byte. The tags and the sequence checks prevent it: a gap at the first applied frame ends the log or is refused; it is never skipped. `tests/cipher.rs` asserts that every outcome lies in the history. A whole file put back is another matter (the crypto pass, below): a log file put back from a history the store left after a cut is refused on the crypto pass's branch where a later file overlaps its sequences; where none does, the newest file for one, it can open as a splice of the two, and is in `ROADMAP.md`.

**Under `crypt`:** any envelope under the reader's key, of any object.

**Under `Kernel`:** anything. Nothing is authenticated beyond the engine's CRCs, and XTS sectors can be replayed per position.

## Checked and sound

### Nonce uniqueness, file kind by file kind

- **WAL records.**
  - Key: a random 32-byte key per log file (`log_begin`, at every new file and every recycled life), wrapped under the store key with AAD `"log\0"||id`.
  - Nonce: 8 random bytes drawn when the `LogCipher` is made (at begin and at every resume, so a reopened torn tail never meets its old nonces), then a u32 count, with the prefix drawn again when the count wraps. The nonce is stored in the record.
  - Each seal takes a fresh nonce, the retry after a failed write's put-back included (`write_sealed` → `seal_into`).
  - Record AAD = (file id, offset, length): a record cannot be moved, repeated or cut.
- **Recycled log.** A new key per life. The last life's records are under the last key and fail their tags.
- **Segments.** A random token and key per segment (`persist_with`). The envelope id comes from `crypt::encrypt`, random per envelope. `Vault::rewrite` refuses to write a file that has an envelope, and `make` over an existing name gives a new token and key.
- **Ordered indexes and form files.** Under the segment key, each envelope with a fresh random id. Form files are written to a temp name and renamed, so a rebuild never reuses an id.
- **Manifest slots and key wraps.** The store key, with one `Nonces` per open shared by both. The AADs are domain-separated: `"manifest"||seq` (16 bytes), `"file"||token` (20 bytes), `"log\0"||id` (12 bytes), the marker head (40 bytes). No sealed blob can be presented as another kind.
- **Marker.** A random 96-bit nonce under the caller's key, at create and at each rewrap. An open only unwraps.
- **Checkpoints.** Refused under `Cipher` and `Kernel` (`Db::checkpoint`, `db.rs` l.50873-50889). `vault::copy` refuses paths under a cipher.
- **One-file store.** Envelopes are extents. Room is written over by new envelopes with new ids, never re-encrypted in place; moves copy ciphertext. Places are in the sealed manifest, with a first-page CRC as a hint.

### Envelope construction

- The chunk index is capped at 2^32 (`Header::new`) in both Rust and JS. GCM's internal 32-bit block counter is separate from the 96-bit IV.
- Chunks are at most 16 MiB and log records at most 4 GiB, both under GCM's per-message limit.
- `plain_len`, the shift, the id and the key id are in every chunk's AAD. The stored length must equal what the header implies. The zeroes between header and first chunk are checked in Rust (`checked_header`) and in JS. `Encrypted::open` verifies chunk 0, so `len()` is authenticated before it is used. JS answers `total` only after a chunk has verified.

### Verification before use

- Every decrypt copies the ciphertext and tag out of the (possibly shared and mutable) mapping first, then verifies the private copy: `crypt` `open_chunk` and `decrypt`, `pager` `Back::open_chunk`, `Stream`, WebCrypto. There is no double-fetch.
- A failed chunk is zeroed, not kept, and not lent; `read_at` zero-fills the whole destination. Form-file failures do not poison the store (`regenerable`, keyed on the engine's own label); every other failure poisons.

### No plaintext in the directory

- The decoy directory makes un-doored paths fail.
- `passes()` is default-deny: only `wal-`, `spare-` and `manifest*` reach the directory, and the engine seals each itself.
- `wal_set_aside` and the `dir-lost` mark are disabled under a cipher. Memfds are `MFD_CLOEXEC`.

### Key handling

- `Key` and `DirKey` zero themselves on drop, and the fscrypt add argument is zeroed after use.
- The `StoreCipher` (with the caller's master key) is taken out of `Options` at open and dropped (`db.rs` l.46278). `Debug` impls print `key_id` or `DirKey(..)` only.
- Randomness for keys, tokens and the store id comes from `getrandom(0)`.

### Kernel mode

- v2 policy, AES-256-XTS for contents, AES-256-CTS for names, `PAD_32`.
- `create` sets the policy on an empty directory before writing anything. `open` requires the exact policy. A key given to a plain directory is refused, and a locked directory with no key is refused by name.

### Test ciphers

- The `Toy` ciphers exist only under `cfg(test)`.

## For an outside cryptographic review

The second review of the crypto pass (`1701c3f..14cd0009`) found the
envelope's version 2 sound: the nonce and its bound, the AAD and context,
no downgrade in either direction, Rust and JS in parity, the kind and token
binding, the fork guard for a libc fork, the one generator. What it and the
audit leave for an outside review:

1. **Key commitment.** AES-GCM does not commit to its key, and in the
   browser a key is chosen by the unauthenticated header (`key(h)`,
   `keyId`): someone who knows one of several keys can make a chunk valid
   under two.
2. **The 64-bit nonce prefix** under a store key that never rotates (the
   birthday bound over every open of a store) and under a finished-file key
   over many objects. Per-object or per-open subkeys, or AES-GCM-SIV.
3. **Freshness, and the in-chain splice.** Rollback and the log cut at a
   record's end are conceded; a log file the slot still needs, replaced by
   its copy from a history the store left, splices two histories
   (`ROADMAP.md`). Whether a deployment needs an anchor outside the
   directory.
4. **Fork, VM-snapshot and raw-clone safety** of the nonce counters: a libc
   fork is seen, a raw `clone` and a resumed snapshot are not.
5. **The adapters and the `Aead` contract**: in-place behaviour on failure,
   constant-time tag compare, the 32-byte key constructor, and the
   requirements the trait does not write down.
6. **The in-crate SHA-256** that version 2's nonce rests on.
7. **A sunset for version 1 reads**, whose nonce is the id's first eight
   bytes, and the cross-version collision (a v1 id beginning with a v2 id's
   hash).
8. **Zeroization** across moves (the store's keys are boxed; the callers'
   key schedules are theirs), swap, and what is still not kept out of a core
   file (below).
9. **Kernel mode, metadata and side channels**: XTS's determinism and
   rollback per sector, what the directory and the cache's timing show, the
   one-file layout across device snapshots.
10. **The read-path obligation**: integrity rests on every read path asking
    `Pager::check` at its end.

## State at the crypto pass (`claude/supdb-pretag-crypto`)

Where the two review sections at the end say otherwise, they are the state; the rows here are as first fixed.

Each finding at the pass's head, by commit, with the test that holds the
fix and the red it was held to (the test failing at `1701c3f`, or the fix's
mutant failing it). Line numbers above are at C0; the sites are named here.

| finding | state | case, fix and test |
|---|---|---|
| nonce from `id[..8]` | **fixed**, `a5e29c8` | Real: `encrypt_with_id` is public and two ids `object \|\| version` share their first eight bytes, so every chunk's nonce repeats; at `1701c3f` two such envelopes of 0x11 and 0x22 XOR to 0x33 throughout (`tests/crypt.rs` `ids_that_share_their_first_eight_bytes_share_no_keystream`, red). Envelope version 2: the nonce's eight bytes are the first eight of SHA-256 of the whole id (the crate's own SHA-256, held to FIPS vectors, `crypt::tests::sha256_is_the_standards`, and to WebCrypto through the record). Version 1 is read as written, never written. `tests/data/crypt-v2.bin` on record beside `crypt-v1.bin`; `tests/crypt.rs` holds the writer to v2 and both readers to both; `web/crypt.mjs` reads both and `web/crypt.test.mjs` runs its whole suite over each record (10,838 checks). Mutants: the v2 prefix put back to `id[..8]` turns the Rust test and the browser's test red. |
| envelope not bound to its object | **fixed**, `a5e29c8` | Real: at `1701c3f` another object's envelope under the same key opens and reads as this one (no API could say which object was wanted). Version 2's tag covers the header and a context the caller names the object by, not stored: `crypt::encrypt_for`, `Encrypted::open_for`, `decrypt_for`, `{ context }` in `decryptingFetcher`/`decryptObject`. A v1 envelope is refused under a context. Tests: `an_envelope_moved_to_another_objects_place_is_refused`, `crypt::tests::a_context_is_held_to_every_chunk`, the v2 record under other contexts (Rust and JS). Mutant: the context left out of the AAD turns both red. Not refused: an envelope of the same context (an older version of one name), stated in the crate docs and README. |
| `cipher_rewrap` overclaims | **doc fixed**, `70d3054a`, `a6f212df` | Argument confirmed by reading `rewrap`/`write_marker`: the store key never changes. `rewrap`'s doc and the README say it moves the store to another caller key and is not a revocation; a rotation of the store's own key is in `ROADMAP.md`. |
| README misstates tampering | **fixed**, `a6f212df` | The README lists what each change does, each with its test: marker (`vault::tests::the_marker_refuses_what_is_not_the_store`), segment and index bytes (`a_changed_byte_is_refused_or_is_where_the_log_ends`), form file (`a_changed_byte_in_a_form_file_takes_the_form_out_of_service_and_not_the_store`), a file under another's name (`a_file_in_another_kinds_place_fails_its_check`), the newer slot (`a_fall_back_under_a_cipher_past_a_slot_whose_log_retired_is_refused`), log records and log headers (`a_changed_byte_is_refused_or_is_where_the_log_ends`); and what is not detected. The vault module docs say the same. |
| log header's kind byte | **fixed**, `fdc74dc7` | Real: at `1701c3f` a chained header with byte 7 changed to loose resumes as loose (`db::wal_sealed::a_sealed_logs_kind_is_held_to_its_key`, red). The file key is wrapped as of its kind (`log_aad(id, kind)`); a header read chained also unwraps as of loose or a run's mark, since `chain` rewrites one byte in place and chained says the most; `mark_loose_run` under a cipher wraps the key again and writes the header whole over a file with no frame. Mutants: no rewrap, and no chained upgrade, each red. The marker moves to version 2, so a build before refuses the store (it would read the new logs as empty) and this build refuses a version 1 store by name (`vault::tests::the_marker_refuses_what_is_not_the_store`). What the kind byte could do was already within "the log cut at a record's end"; what it cannot do now is end the log at a chained file's start. |
| `.sup`/`.o`/`.z` under one key, no kind in the AAD | **fixed**, `fdc74dc7` | Real: `x-T.o` copied over `x-T` passed its tag and reached the segment reader, which answered "no valid supdb checkpoint" (the binding's mutant, red). Each envelope's context is its kind and token (`Disk::context`). `a_file_in_another_kinds_place_fails_its_check`. An older `.z` of the same segment has the same context and still passes the tag; the form file's own identity check is what refuses it. |
| lengths from headers before any tag | **bounded**, `70d3054a` | `Vault::len` answered a header's length with no check: a header changed to 10,001 or 2^40 was answered (the check's mutant, red in `vault::tests::a_length_read_before_any_tag_is_held_to_the_envelope`). It is held to the envelope's stored length first, as `checked_header` holds `Back::over`'s; what `Paged::make` allocates from that length is a few bytes a 4 KiB chunk of an envelope on the device, and the view is address space. The callers of `vault::len` are sizing and budget decisions; none allocates by it. Every chunk's tag covers the length, so the first read refuses a changed one. Not done: verifying chunk 0 at `Back::over`, which would decrypt a chunk a file at every open. |
| unzeroed key copies, no `MADV_DONTDUMP` | **fixed**, `70d3054a` | `unseal` answers `crypt::Wiped`, zeroed to its capacity at drop; keys go straight into `Key` (`unseal_key`); `crypt::decrypt`'s buffer is wiped; a reader's remembered chunks on the dropping thread are zeroed (`crypt::tests::a_dropped_reader_leaves_no_plaintext_remembered`, mutant red); the log key kept for a rewrap is a `Key`. `MADV_DONTDUMP` on the pager's file views, the stream's view and `Kept` (door modules `pager`, `crypt`). Left: other threads' remembered chunks until reused, the caller's `Aead` key schedules, swap. |
| key prefixes in error messages | **fixed**, `fdc74dc7` | At `1701c3f` the open of a segment named it `par-…--6b2d434c522d…sup`, a fence in hex, and its format error hid the cache's tag failure. Under a cipher the cache's labels, `Seg::open_full`'s refusals and `open_refusals` name a file by its kind field and envelope name (`vault::shown`, `label`), and a failed segment open answers the cache's failure first (`Seg::refused`). `a_file_in_another_kinds_place_fails_its_check` asserts no fence in the message. |
| RNG differs | **fixed**, `a5e29c8`, `70d3054a` | `crypt::random` (getrandom on Linux, `/dev/urandom` on other unix) is the one source; the vault draws from it. `encrypt` stays `cfg(unix)`. |
| examples: literal keys, `OUT.tmp` | **fixed**, `70d3054a` | The keys say they are demonstration keys. `examples/crypt.rs decrypt` over an envelope with chunk 300 changed left `out.tmp` holding the verified prefix at `1701c3f`; it removes it now (run by hand). |
| nonce budget, fork and VM clones | **guarded and documented**, `70d3054a` | A child of `fork` drew the parent's next nonce (`vault::tests::a_forked_child_takes_no_nonce_its_parent_takes`, mutant red). `pthread_atfork` raises a count in each child and `Nonces::take` draws a fresh prefix when it moved. The birthday bound over a store's opens and copies the process cannot see (VM snapshots, checkpoints) are in the vault's docs and `Nonces`'s. |
| `Aead` contract, kernel mode, metadata | **not this pass** | Left as the audit wrote them, for the outside review (decision 7). |

`format.md` F14 is fixed at `a57c4949`: a crash at a rotation left by a store
that recycled, opened with `recycle_wal` off, was refused "not this store's
log" (`a_recycled_log_under_a_cipher_holds_what_was_committed_and_no_more`,
red at `fdc74dc7`); `Wal::replay` no longer takes the option and reads that
header as the empty log it is, whatever the option says.

The two shapes read as an empty log (the low above) are the wal-format
pass's; the README's sentence on a changed log header says what they do at
this head.

The wall's count of the pass's couplings is declared at `5533475e`
(`tests/data/couplings.txt`, `scripts/raises.txt`), and `db::wal_sealed`
is on Linux alone at `8aba0f1f`, as the vault's tests are.

Clear-path functions the pass touched: `Seg::open_full` (its three error
arms call the cold `Seg::refused`, nothing on its success path),
`Db::open_refusals` (refusal messages only), `Wal::replay` (the
`recycles` argument removed) and its two callers in the open, and
`Wal::mark_loose_run` (a test of `self.enc` before its one-byte write,
once a run's close). `Wal::begin` and `Wal::resume` changed only past
their test for a vault.

The outside review's questions stand, with two answered in part: (1) the
nonce prefix is now drawn from the whole id, so the bound is the same for
ids of any shape; (6) a fork is seen, a VM snapshot is not.

The gate at `8aba0f1f`, each group on its own under a TMPDIR of its own,
each by its own last line: build, test, stride, onefile, lint, wasm (the
browser reader's test, 10,838 checks over both records), bench, lists and
enc, all passed. The fuzz past the gate's ranges,
`sh release/findings/hostile-input/fuzz-long.sh cipher 24 1024 50 3`
(`ZFUZZ_CIPHER=1`): 20 blocks of 50 seeds, 20 ok, 0 failed, 57694 chunks
decrypted summed over the blocks' lines. `scripts/cost.sh` was not run
here; the coordinator counts.

### The regression review of `1701c3f..14cd0009`, fixed

| item | state |
|---|---|
| 1. the kind byte's fix did not hold at the open | Real: `Wal::replay` read any failed resume of a header with the sealed name and a kind as an empty log, so byte 7 changed from 4 to 5 opened silently without the file's commits (`a_changed_byte_in_a_logs_header_is_refused_or_reads_as_nobodys`, red at `14cd0009`: "kind 5: opened"). `Wal::sealed` tells three cases apart: a key that unwraps under a kind the header may say; one that unwraps as of another, refused by name with the directory as found; one that unwraps under no kind, read as empty (another file's, the rotation's crash state). The store test changes the newest log's name bytes, its kind byte to every other kind and to none, and each byte of its key. The one change taken, loose to chained, is held in a store (`a_loose_logs_kind_changed_to_chained_is_taken`; mutant: chained taken over no other, red). `db::wal_sealed` is gone. |
| 2. `mark_loose_run`'s cipher arm unreachable | Confirmed: every ordered table under a cipher is logged, and a logged run is never loose. The arm, `LogCipher::rewrap` and its key are gone; `mark_loose_run` is as at `1701c3f` with a `debug_assert` that the log is not sealed. |
| 3. README claims | The log header bullet names what each byte does with both tests; the swap bullet says the index, the segment and another segment's envelope, each in `a_file_in_another_kinds_place_fails_its_check`; the cipher section says its layout is not yet promised. |
| 4. the marker's reserved word | Its own refusal (`vault::tests::the_marker_refuses_what_is_not_the_store`). |
| 5. the worker's context | `open({ .., context })` passes it at the three call sites; `web/crypt.test.mjs` opens the record through the worker under its context and under none (red without the change). |
| 6. `vault::check` 1 to 2 | Not declarable: the ratchet's base is `b3a043dc`, where it was 2, and a raise line that matches nothing is refused. Kept, as item 9 says. |
| 7. tests | F14's premise asserted, and a commit and reopen under `recycle_wal: false`; the fork test closes its write end and checks the child's status; the marker's version and reserved word refused by `Db::open`, the directory byte for byte (`a_marker_of_another_layout_is_refused_by_the_open`). |
| 8. nits | `log_resume` returns a failed draw as an error; an envelope names itself in a failed chunk's message (`Back::named`); `Header::encode`'s doc; the empty-log header shapes, chunk 0 at `Back::over` and copies a process cannot see are in `ROADMAP.md`. |
| 9. the wall | Against `1701c3f` the pass adds `vault::shown` (4), `Seg::refused`'s `vault::check` (1), three counts in the vault's length test (its stored name bound once) and one log-record count; `Wal::resume`'s four lines are `Wal::sealed`'s, as many. Declared in `scripts/raises.txt`, for Bright to confirm. |

### The cryptographic review of `1701c3f..14cd0009`, fixed

| item | state |
|---|---|
| F1, a retired log file put back splices two histories | Real (`a_retired_log_put_back_from_another_history_is_refused`, red at `a764ab9d`: opened with key 0 at batch C's value and key 20 at B's, from the abandoned history). The rule the review proposed, refusing a file older than the slot's `needs_log` that holds records the slot does not cover, refused an honest crash state: `needs_log` is raised past a file still waiting to retire, by design (`Maint::needs_log`'s doc), and `tests/onefile.rs`'s `a_seal_cut_between_its_landing_and_its_sync_leaves_room_nobody_names_under_a_cipher` under the stride switch left a slot covering to 4010, needing log 6, with `wal-3` to `wal-5` holding 4010 to 4811 (29 of 48 runs red). What the splice shows instead is a sequence held twice: the live log's records at the sequences the put-back tail took, which replay skipped. Under a cipher the open now refuses a record skipped as below `from` that lies at or above what the slot covers (`Wal::overlap`, the `floor` of `Wal::replay`), the directory as found; the onefile case 48 of 48 green, and a covered file a crash left in place opens. Left: a put-back file nothing after it overlaps, the newest for one, in `ROADMAP.md`, and the README and the vault's docs say so. |
| F2, the kind byte in full | The sealed header carries in the clear the id it was written for, and its key wrapped as of that id and its kind; the three-kind rule is gone. `chain` writes the header whole from the kind on, the key wrapped as of chained (kept wrapped in `LogCipher` from the begin or resume, so the key itself is not kept). A header that does not open as what it says is refused, whatever the option; one the store wrote for another file is the rotation's crash state and reads as empty. Crash windows of `chain`: the write is one write of 69 bytes inside the first sector, before the sync; the device holds the loose header or the chained one, each opening as itself (`a_loose_log_chained_in_place_opens_either_side_of_the_write`, which opens the file under each, and refuses the kind byte alone changed; mutant: the byte alone written, red). A write torn inside a sector is outside the model, as it is for the header `begin` writes. Every byte of a header refused: `a_changed_byte_in_a_logs_header_is_refused`. |
| F3, copies of a key across moves | `Key` is a box: a move moves a pointer, and the drop zeroes the one place; the log key is no longer kept at all. |
| F4, lengths before any tag | `Vault::len` requires the store's chunk shift and version 2. `Back::over` verifies chunk 0 before a view is sized (a sixteen-gibibyte sparse envelope under an agreeing header refused at the map, `vault::tests::a_length_read_before_any_tag_is_held_to_the_envelope`; mutant red); the price is one chunk decrypted a file at its open. `Encrypted::open_for` verifies chunk 0 before it begins its kept plaintext, and a reader that keeps takes that chunk into its place, decrypted once (`crypt::tests::a_header_is_held_to_its_tag_before_its_length_sizes_anything`; mutant red). A segment under its index's name now fails at the index's open, and the index is made again from the segment (`a_file_in_another_kinds_place_fails_its_check`). |
| F5, core files | The stream's view's advice is gone (the view is `PROT_NONE`); the advice is best effort, unchecked, and the docs say so. Not covered: a stream's ring buffers (heap), a writer's mapping of its memory file, the log's plaintext during replay, a remembered chunk's buffer moved by a resize, what a reader copies out, the memtables, the callers' key schedules. |
| F6, names with fences | A merge's input and the persist's refusal named by label. |
| F7, F8 | The crate docs say "by chance" is of ids nobody chose to collide, and name the v1/v2 collision. `pthread_atfork`'s return is checked (a store that cannot watch for a fork draws no nonce), and a raw `clone` is named as unseen. |
| F9 | `log_resume` returns a failed draw as an error (with item 8 above). |
| `parseHeader` over a view | Real: a Node `Buffer` view at an offset read as version 0 (`web/crypt.test.mjs`, red). It copies the header and reads it by its own offset. |

The gate after both reviews, at `9e2f74d5`, each group on its own under a
TMPDIR of its own, each by its own last line: build, test, stride,
onefile, lint, wasm (the browser reader's test, 10,843 checks), bench,
lists and enc, all passed. The fuzz past the gate's ranges,
`sh release/findings/hostile-input/fuzz-long.sh MODE 24 1024 50 3`:
`cipher` 20 blocks ok, 0 failed, 57,719 chunks decrypted over the blocks'
lines; `onefile` 20 blocks ok, 0 failed (the range asserts a store kept
files in its data file).

`src/db.rs vault::check code` goes from 1 at `1701c3f` to 2 with
`Seg::refused`, and has no line in `scripts/raises.txt`: the ratchet's
base is `b3a043dc`, where it was already 2, so against the base it is no
raise, and a line declaring one matches nothing and is refused.

The coordination branch at `6f276d7` merged in at `6832dc64` (four
conflicts, each kept whole from both sides: the ROADMAP's items,
raises.txt's lines, `write_envelope_at` bound to its file with the
guarantees pass's poison check, and `LogCipher` holding both the chained
wrap and the cache whose failure `seal_into` answers). The wall's
measured counts are its listed ones on the merged tree.

On the merged head `bdf1e7e4`, one run of the gate, each group on its own
under a TMPDIR of its own, each by its own last line: build, test,
stride, onefile, lint, wasm (10,843 checks), bench, lists and enc, all
passed. The run before it was red in test by
`tests/durable.rs` `a_failed_seal_drops_no_held_batch_it_would_have_covered`,
a store in the clear under the held log, which fails 2 of 20 runs alone
on the coordination branch at `6f276d70` too: not this pass's, and the
coordinator's to place. The fuzz past the ranges,
`sh release/findings/hostile-input/fuzz-long.sh MODE 24 1024 50 3`:
`cipher` 20 blocks ok, 57,518 chunks decrypted; `onefile` 20 blocks ok.

## The low "two header shapes read as an empty log", after HM-1 and the crypto pass

HM-1 (`claude/supdb-pretag-wal-format`) left both shapes to this finding: each is decided before any frame is walked, and in each what is gone is what a walk would verify anything behind it with. On the merged branch:
- A sealed header whose key does not unwrap as what it says is refused, whatever `recycle_wal` says (`Wal::sealed`, this pass); a header the store wrote for another file reads as empty, the rotation's crash state.
- A first sector of zeroes still reads as an empty log, before any key is asked: the sector holds the file's key, so nothing behind it can be unsealed, no copy is kept and `Db::log_read_short` names nothing. Plain, the same shape keeps the file's bytes under `wal-<id>.aside` and is named there. Telling it from a crash needs what the store knows of the file from elsewhere (the manifest's `needs_log`, the chain's next file), this finding's proposal, still open.
