# Hostile input: what every reader does with bytes an attacker made

Run at `98e4e8f4` (C0 = `b3a043dc` plus the cost count's fix, phase 1's first removals and `release/`; `src/` here is the tree the coordinator's branch carries), 2026-11-28 between 09:10 and 10:40 UTC, on a machine of its own. Read-only to the engine. Nothing under `src/` or `tests/` was changed.

Every reader was driven with bytes made to break it:
- the segment readers (`Blob` lent from memory, `Blob` over a real file mapping, `Blob` over a copying source, `SparseBlob`);
- `Db::open` over a store directory with one of its files changed (segments, both manifest slots, the WAL, the run temp file, ordered indexes), as a plain store, a store in one file (`store.one`) and a store under a cipher (envelopes, sealed slots, the sealed log, `supdb.cipher`);
- the `crypt` envelope through `crypt::decrypt` and `Encrypted`, with the segment readers on top;
- the browser reader (`web/supdb.mjs` over the wasm module) through `openMemory`, `openCached` and `openSparse`.

A reader passes a case when it returns an error, or answers what was written. It fails when it panics, hangs, allocates more than 256 MiB in one request, traps (wasm), or answers, without an error, a value that was never written (a *misread*). Store cases are held to the key's whole history: an answer that equals any earlier committed state counts as an answer, not a misread. Those are counted separately as "opened at an earlier state".

## Findings

| id | sev | finding | where | proposed fix |
|---|---|---|---|---|
| HI-1 | **high** | **Zeroing one 8-byte word turns off the key section's checksum, and the reader then answers from damaged bytes.** `checksum_words` takes `crc_off == 0` to mean "this section has no row". A section that has a row and has its `crc_off` word zeroed is read unverified, so any other damage in the section is answered as fact. With the word zeroed and one bit flipped past the header, 385 of 600 cases open and answer wrong (keys absent, wrong counts), in all six segment shapes, natively and in the browser. Raw damage finds it unaided: all 26 silent misreads in 20,000 random raw mutations were zero runs over byte +160 of the key section, and all 26 vanish when that word is restored. The zeroed word alone misreads nothing (6 of 6 cases). The rule "a row named with an impossible shift is damage, not absence" covers the shift and not this word. | `src/flatindex.rs:366-370` (`checksum_words`); `Blob::open_with` at `src/blob.rs:1110` (`if idx.crc_off != 0`); `SparseBlob::open_with` at `src/blob.rs:3400` | Take a row as absent only where the section's stored length (`key_stored`, under the superblock's FNV) is exactly the section with no row. Otherwise `crc_off == 0` is damage and refuses. Add a test that zeroes the word and flips a byte behind it. |
| HI-2 | **high** | **Lengths in the file size an allocation before anything checks them against the object.** `bytes::take` resizes its scratch `Vec` to `len` and only then calls `read_at`, which refuses. `len` is a block's stored length from the block table, which no checksum covers. One flipped byte asks for up to 4 GiB per read. In the same way, `Blob::with_extent` sizes its decode buffer from the block table's uncompressed length, and `Sec::read` runs `vec![0u8; len]` with the superblock's `key_stored`/`blk_stored` before any range check; `pick_super` checks `high_water` against the object but neither section's end. Over a copying source, a forged superblock then panics on "capacity overflow" (len > isize::MAX), in both profiles. Below that it is one allocation of the forged size, which aborts the process under any memory bound smaller than the request. Seen: 9 of 20,000 raw cases and 9 of 20,000 forged cases asked for 0.5 to 4.0 GiB in one allocation; 3 forged superblocks panicked. The browser reader did not trap on these cases. | `src/bytes.rs:284-298` (`take`); `src/blob.rs:2168-2170` (`dec.resize(un, 0)`); `src/blob.rs:481-496` (`Sec::read`); `src/blob.rs:308-339` (`pick_super`) | In `take` and `Sec::read`, check `off.checked_add(len) <= src.len()` before sizing anything. In `pick_super`, refuse a section whose `checked_add` end passes `high_water` or the object. At open, hold each block-table entry's stored length to the file and its uncompressed length to the block size, or put the table under the key section's row. |
| HI-3 | **high** | **`SparseBlob::open` panics on a forged superblock offset.** The superblock is guarded by an FNV, which anyone can recompute. With field 3 (`key_off`) at `0xfffffffffffff000` or `u64::MAX`, in every shape: a checked build panics on an add overflow (24 cases). In release the add wraps, and the open panics on an out-of-range index into its verified-piece bitmap (10 cases). Random forgeries of the superblock page reach the same line (1 in 17,000). | `src/blob.rs:3397` (`sb.key_off + foff as u64`); `src/blob.rs:3509` (`s.verified[p / 64]` in `verify_span`) | `checked_add` every offset sum in the sparse open, and refuse a section that does not lie inside the object (the `pick_super` check in HI-2 covers it). |
| HI-4 | **high** | **The browser reader traps on a key-section header word that the 64-bit reader refuses.** `parse_head` computes `recs_cap = rd_u64(104).max(recs_len) as usize`. On wasm32, `0x1_0000_0000` or `1 << 62` narrows to 0, and the next line's `clamp(recs_len, recs_cap)` has min > max and panics. Under `panic = "abort"` that is `unreachable`, and the instance is dead. This happens in `openMemory` and `openCached`, in all six shapes (24 traps), with the row recomputed. The native reader refuses the same bytes. `format.md` F13 named this narrowing by reading, and this is its reproducer. | `src/flatindex.rs:2181-2182` (`parse_head`); every `rd_u64(..) as usize` in `parse_head`, `Header::parse`, `Super::decode` | Use `usize::try_from(..).ok()?` for each u64 word on every path the wasm build compiles. Never `clamp` file values: use `min`/`max`, which cannot panic. Run `wasm/drive.mjs` in CI over a dumped set. |
| HI-5 | **high** | **A key over 65,535 bytes is stored as a different key, silently, in release** (`format.md` F1, now run). `db.put` of a 65,536-byte key, then a commit, stores it under the **empty key** (`65536 as u16 == 0`): a read of the real key answers nothing, and a scan shows a 0-byte key, so the write lands on another key's values. A 70,000-byte key is stored as its first 4,464 bytes. A checked build panics (`a key fits a record's length word`) instead. 65,535 bytes round-trips through the memtable, a flush and a reopen. | `src/db.rs:19773` (the debug assertion); the `key.len() as u16` sites `format.md` F1 lists | `format.md` F1's: refuse a key over 65,535 bytes at every write entry point, and test 65,536 at put, read, flush and reopen. |
| HM-1 | medium | **A changed byte in the middle of the newest WAL reads as a torn tail.** The open drops every acknowledged, synced commit after it, with no error, in all three kinds of store. A single-bit flip at any of bytes 8..511 of the newest log opens at an earlier state in 504 of 512 cases (the other 8 refuse), in the plain store, under a cipher and in one file alike. Over the whole file, 848 of 3,000 plain-WAL mutations (900 of 3,000 under a cipher) open at an earlier state. The commits after the damage are still in the file, intact, with consecutive sequence numbers. The walk does not look past the first frame that fails. `crypto.md` reported this under a cipher, by argument, for the log header; it holds for every frame, and for the plain store. | `src/db.rs:10272-10295` (`Wal::replay_frames`: a frame that does not verify `break`s the walk) | Where a frame fails, scan on for a later frame that verifies with a sequence above the last applied one. If one is found, refuse as damage (`Db::lost`), not as a tear. A torn tail has nothing valid after it; damage does. |
| HM-2 | medium | **A valid segment from the public writer is refused on read: a key with no values, written with `set_inline_max(0)`.** All three `Blob` readers answer "a partial block read needs per-chunk checksums" for each such key, on the file exactly as `SegmentWriter` wrote it, in a process of its own: 3 of 302 keys, which are the shape's three keys with no values. The other five shapes, which inline small runs, read every key. This is not hostile input. It is a valid file that a reader refuses, found by the harness's pristine check. | `src/blob.rs:2063-2071` (`verify`'s `whole` arm, reached from `with_extent` for an empty block extent) | Read a zero-length extent as an empty run without touching its block, or have the writer inline an empty run whatever `inline_max` says. Add the shape (no values, `inline_max = 0`) to `tests/segwriter.rs`. |
| HL-3 | low | **A segment lent from an address that is not 8-aligned is refused.** `MappedBlocks::parse`/`get` and `parse_record_tail` check that the bytes they are about to view as `BlockRec` or `Ext` are aligned, and refuse where they are not. That keeps the `unsafe` casts sound, but it makes a valid file's readability depend on where the caller's buffer starts. Every shape, lent through `SliceBytes(&buf[k..])` for k = 1..7, is refused at open ("the block table is not readable"): 42 of 42 cases. Miri found it first: three `flatindex` unit tests fail under Miri because Miri does not give a `Vec<u8>` the 16-byte alignment a native `malloc` does (`unsafe.md`). Mapped and copied sections are aligned in practice, which is why nothing native had seen this. | `src/flatindex.rs:731`, `3824-3826`, `3877-3879` | Read `BlockRec` with `ptr::read_unaligned` (it is `Copy`, all integers). For `&[Ext]`, borrow where aligned and copy into a small buffer where not, rather than refusing. |
| HL-4 | low | **`format.md` F5, now run: a segment written with checksums off becomes unreadable once a writer with checksums on runs in the same process.** Shape 4 (checksums off) reads every key when it is the only segment its process wrote. Written beside segments with checksums on, 178 of its 302 keys answer "block checksum mismatch" in all three readers. | `block::CHECKSUMS` (`format.md` F5) | `format.md` F5's: record the setting in the file, and pass it per writer. |
| HL-1 | low | **Under a cipher, a damaged derived file refuses the whole store.** A changed byte in an ordered index's envelope (`x-<token>.o`) fails its tag, and the open answers "a file of the store under its cipher did not read, and nothing read from the store since is to be trusted". The same damage in a plain store's `ord-*.oidx` is rebuilt (`Db::ord_rebuilt`). This is availability, not safety: nothing is misread. | `src/db/pager.rs` (`Back::open_chunk`, the poison); `src/db/vault.rs` | Treat a failed tag on a `.o` or `.z` envelope as the plain store treats a bad ordered index: rebuild it from the segment. `pager.rs`'s `regenerable` already does this for form files. |
| HL-2 | low | **`Db::crash` keeps about 10 mappings and 0.5 MB of the process for good, each call.** 500 open-and-crash cycles grow the process from 73 mappings and 20 MB resident to 5,062 mappings and 329 MB. After about 7,000 the open fails with `block: out of memory (mmap)` at `src/db/blocks.rs:1267`. Open-and-close holds steady at 70 mappings and 20 MB. The seam is `#[doc(hidden)]` and keeps its store by design (`ManuallyDrop`). A test that crashes thousands of times in one process will run out of mappings, as this harness did at first. | `src/db.rs:53553` (`Db::crash`) | Say in its doc that the memory is kept for good. Or free the store's anonymous memory in `crash` once its threads have ended, since a dead process's memory is gone anyway. |

No hang was found anywhere. No crash or misread was found in: the manifest slots (3,000 targeted cases per kind of store), the run temp file, a store in one file's `store.one` (3,000), the vault marker (3,000), the sealed slots and sealed log, or the `crypt` envelope (4,150 cases: random changes, every header field at its extremes, and truncations at, beside and inside each chunk boundary, at three chunk sizes). Every change to an envelope was refused by `crypt::decrypt`. The answers of every `Encrypted` that did open were exact.

## Evidence

Every command below runs from the repository root unless it says otherwise, on a tree at `98e4e8f4`, with a `TMPDIR` of its own:

```sh
export TMPDIR=$(mktemp -d) && TMPDIR=$(cd "$TMPDIR" && pwd -P)
cd release/findings/hostile-input/harness
cargo build --release                 # the checked profile's checks: overflow checks, debug assertions
cargo build --profile plain           # the shipped release profile's: neither
```

`release` here is the harness's own profile, which turns overflow checks and debug assertions on to match `--profile checked`. `plain` is the crate's shipped release behaviour. Each harness target prints only failing cases, each as `PANIC`, `ALLOC`, `MISREAD` or `HANG`, followed by one summary line. `HOSTILE_BT=1` adds the engine's frames to a panic or to the first large allocation, and `HOSTILE_WHY=1` prints each refusal and each earlier-state open. The harness is `harness/src/main.rs`. Its segments come from the public `SegmentWriter` in six shapes: default; every value in blocks; compressed; 512-byte blocks; checksums off; compact records off. Each holds 302 keys, including the empty key and a 33-byte `0xff` key, with runs of 0, 1-3 and 30 values, fixed-width runs, and empty and 3,000-byte values.

### Segment readers

| run | command | cases | opened | refused | failures |
|---|---|---|---|---|---|
| raw mutations (flips, set bytes, `0xff` and zero runs, u32/u64 words at 0, 1, 0xff, 0xffff, 2^31-1, 2^32-1, 2^32, 2^63-1, 2^64-8, 2^64-1, truncation, extension) over the superblock page, the key header, the key section, the block table and blocks, or anywhere | `./target/release/hostile segment 0 20000` | 20,000 | 14,322 | 5,678 | 26 MISREAD (HI-1), 9 ALLOC (HI-2) |
| the same, shipped profile | `./target/plain/hostile segment 0 2000` then `2000 20000` | 20,000 | 14,322 | 5,678 | the same 26 + 9 |
| the same mutations, the key section's row and both superblock FNVs recomputed (a forger's file) | `./target/release/hostile segforge 0 20000` | 20,000 | 16,150 | 3,846 | 9 ALLOC (HI-2), 4 PANIC: 3 capacity overflow at `Sec::read` (HI-2), 1 at `blob.rs:3397` (HI-3) |
| the same, shipped profile | `./target/plain/hostile segforge 3000 20000` | 17,000 | 13,732 | 3,265 | 7 ALLOC, 3 PANIC (capacity overflow) |
| each of the 16 superblock words at 15 extremes, in one slot and in both, FNV recomputed; each of the 24 key-header words, and each half-word, at 12 extremes, row recomputed | `./target/release/hostile superfields` | 8,064 | 6,754 | 1,286 | 24 PANIC at `blob.rs:3397` (HI-3) |
| the same, shipped profile | `./target/plain/hostile superfields` | 8,064 | 6,754 | 1,300 | 10 PANIC at `blob.rs:3509` (HI-3) |
| the key section's `crc_off` word zeroed, one bit flipped behind the header | `./target/release/hostile crcoff 0 600` | 600 | 600 | 0 | 385 MISREAD (HI-1) |
| the word zeroed alone | `./target/release/hostile crcoff 4294967296 4294967302` | 6 | 6 | 0 | 0 |
| HI-1's attribution: every raw misread rerun with the `crc_off` word put back | `HOSTILE_RESTORE_CRCOFF=1 ./target/release/hostile segment S S+1` for each of the 26 seeds | 26 | | | 0 |

Single reproducers:
- HI-1: `./target/release/hostile segment 673 674` (a 59-byte zero run in the key header, after which `read_all` answers 0 values where 1 was written) and `./target/release/hostile crcoff 0 1`.
- HI-2: `HOSTILE_BT=1 ./target/release/hostile segment 52 53` (4,294,967,295 bytes at `bytes.rs:296`), `segment 9967 9968` (4,294,907,220 bytes at `blob.rs:2170`), and `HOSTILE_BT=1 ./target/release/hostile segforge 6936 6937` (capacity overflow, `Sec::read` at `blob.rs:494` under `Blob::open`).
- HI-3: `./target/release/hostile superfields 2>&1 | grep f3=`.

The pristine files, read whole through each `Blob` reader (`lent`, `copying`, and `mapped` over a real file mapping):
- `./target/release/hostile pristine` with all six shapes written in one process: shape 1 has 3 errors (HM-2) and shape 4 has 178 (HL-4).
- `HOSTILE_ONLY_SHAPE=N ./target/release/hostile pristine`, one shape a process: shape 1 has 3 errors (HM-2), and every other shape reads every key. `HOSTILE_WHY=1` names the erring keys, which are those with no values.
- `./target/release/hostile unaligned`: each shape lent at +0..+7 bytes from an 8-aligned address. Every +1..+7 case is refused at open (HL-3), 42 of 42.

Each misread line names only the first reader that answered wrong, which is the lent `Blob` because it runs first. The three `Blob` sources and `SparseBlob` share the key section's parse. The browser reader's 50 misreads under `crcoff` (below) are the same defect in a different reader.

### Store directories

`build_store` writes three phases: a load of 1,502 keys with appends, flushed; overwrites, flushed and settled; then appends left in the WAL, synced, and a crash. Every key's state after every commit is kept. Each case copies the directory, changes one file (half the time in its first 4 KiB), opens with the same `Options`, reads every key, counts and scans, and closes.

| run | command | cases | opened | refused | failures |
|---|---|---|---|---|---|
| plain store, any file | `./target/release/hostile store 0 20000` | 20,000 | 14,827 | 5,173 | 0 |
| store in one file, any file | `./target/release/hostile onefile 0 8000` | 8,000 | 6,623 | 1,377 | 0 |
| store under a cipher, any file | `./target/release/hostile cipher 0 8000` | 8,000 | 3,785 | 4,215 | 0 |
| per file (append the file's prefix): `wal`, `manifest`, `direct`, `par` (plain); `wal`, `manifest`, `direct`, `store.one` (one file); `wal`, `manifest`, `supdb.cipher` (cipher) | `./target/release/hostile KIND 0 3000 PREFIX` | 3,000 each | | | 0 each |
| the newest WAL, every mutation | `HOSTILE_WHY=1 ./target/release/hostile store 0 3000 wal` | 3,000 | 1,719 (848 at an earlier state) | 1,281 | 0 (HM-1) |
| the same under a cipher | `HOSTILE_WHY=1 ./target/release/hostile cipher 0 3000 wal` | 3,000 | 1,567 (900 earlier) | 1,433 | 0 (HM-1) |
| bit 0 of each of the newest WAL's first 512 bytes | `HOSTILE_WHY=1 ./target/release/hostile walhead 0 512`, `walhead-cipher`, `walhead-onefile` | 512 each | 505 (504 earlier) each | 7 each | 0 (HM-1) |
| a key of 65,535, 65,536 and 70,000 bytes | `./target/release/hostile bigkey`; `./target/plain/hostile bigkey` | 3 | | | 2 PANIC; 2 MISREAD (HI-5) |
| mappings over repeated opens | `./target/release/hostile leak 0 501 crash`, `... close` | 501 each | | | 73→5,062 mappings and 20→329 MB (crash); 70→70 and 20→20 MB (close) (HL-2) |

HL-1: `HOSTILE_WHY=1 HOSTILE_TRACE=1 ./target/release/hostile cipher 0 20` prints each case's file and its refusal. In the run here, seed 17 changed `x-<token>.o` and the open refused the store. Under a cipher, tokens are random, and a store's seals and merges land on the upkeep's schedule, so the file list, and so the file a seed picks, can differ between runs. The store rows' counts therefore move a little from one run to the next, and their zeros of failures do not.

### Under AddressSanitizer

The `unsafe` code past each reader's checks (the `&[Ext]` and `BlockRec` views, the LZ4 decoder, the mapping lends, the pager) is checked for out-of-bounds access by building the harness under ASan:

```sh
cd release/findings/hostile-input/harness
CARGO_TARGET_DIR=$(mktemp -d) RUSTFLAGS=-Zsanitizer=address \
  cargo +nightly build -Zbuild-std --target x86_64-unknown-linux-gnu --release
ASAN_OPTIONS=detect_leaks=0:allocator_may_return_null=1 HOSTILE_SECS=300 \
  $CARGO_TARGET_DIR/x86_64-unknown-linux-gnu/release/hostile TARGET FROM TO
```

The result is **0 AddressSanitizer reports** in 22,410 cases. The table gives the harness's own failures, which are the findings above:

| target | cases | harness failures |
|---|---|---|
| `segment 0 5000` | 5,000 | 11 (HI-1, HI-2) |
| `segforge 0 5000` | 5,000 | 4 (HI-2, HI-3) |
| `superfields` | 8,064 | 24 (HI-3) |
| `crcoff 0 120` | 120 | 69 (HI-1) |
| `envelope 0 1000` | 1,326 | 0 |
| `store 0 1500` | 1,500 | 0 |
| `onefile 0 800` | 800 | 0 |
| `cipher 0 800` | 800 | 0 |

### The browser reader

```sh
cargo build --release --lib --target wasm32-unknown-unknown \
  --config 'profile.release.opt-level="z"' --config 'profile.release.lto="fat"' \
  --config 'profile.release.codegen-units=1' --config 'profile.release.panic="abort"' \
  --config 'profile.release.strip=true' --config 'profile.release.debug=false'
# (web/build.sh's line, with CARGO_TARGET_DIR set to a directory of your own)
D=$(mktemp -d); cd release/findings/hostile-input/harness
for t in "segment 0 3000" "segforge 0 3000" "superfields 0 0" "crcoff 0 300"; do
  HOSTILE_DUMP=$D ./target/release/hostile $t; done
cd ../../../..; node release/findings/hostile-input/wasm/drive.mjs $CARGO_TARGET_DIR/wasm32-unknown-unknown/release/supdb.wasm $D
```

The result: 14,364 cases, 11,605 opened, 24 traps (HI-4: `keyheader shapeN w13=0x100000000` and `w13=0x4000000000000000`, in `openMemory` and `openCached`; none in `openSparse`), 50 misreads (`crcoff`, HI-1, capped at 50 lines), and no other driver error. The driver checks itself on the six pristine shapes, each marked for checking: 6 opened, 0 misreads. The four HI-2 cases (segment and segforge, seeds 52 and 74) open and read in the browser reader with no trap.

### The differential fuzz past the gate's ranges

`sh release/findings/hostile-input/fuzz-long.sh MODE FROM TO 50 2` runs one process per 50 seeds, each in a `TMPDIR` of its own, under a 30-minute timeout. It keeps each block's summary line in `out/fuzz-MODE-FROM-TO.log`. Between 09:19 and 10:04 UTC (from 09:19:56Z, through `fuzz_range` unless noted):

| mode | seeds | blocks | mechanism count |
|---|---|---|---|
| `ZFUZZ_CIPHER=1` | 24..3024 | 60 ok, 0 failed | 180,860 chunks decrypted, summed over the blocks' lines |
| `ZFUZZ_ONEFILE=1` | 24..3024 | 60 ok, 0 failed | the range asserts a store kept files in its data file (`tests/fuzz.rs:3243`) |
| plain | 24..3024 | 60 ok, 0 failed | |
| `ZFUZZ_OPTVARY=1 ZFUZZ_CACHE=all` | 0..1000 | 20 ok | |
| `ZFUZZ_ONEFILE=1 ZFUZZ_OPTVARY=1 ZFUZZ_CACHE=all` | 0..1000 | 20 ok | |
| `fuzz_range_under_a_cipher_that_does_not_fit_its_cache` | 24..1024 | 20 ok | |
| `concurrent_range` | 4..104 | 2 ok | |

The gate runs 0..24 of each. Nothing failed past it.

## What was not run, and why

- **Form files** (`zpg-*.zpg`, `x-*.z`): no store the harness built kept one under the default options, so no case changed one. Their trailer and page checks were read in `format.md` and not driven here. A `ZFUZZ_ZPAGES`-shaped store in `build_store` would reach them.
- **Values or records of 4 GiB or more** (`format.md` F9, F13's 4 GiB object): not run, because they need many gigabytes of input per case.
- **A newer sealed-slot version** (`format.md` F3's medium): this is a refusal a later release would need, not a damage case. Not run.
- **AddressSanitizer over the whole store paths' longer ranges:** the ASan runs below are shorter than the plain runs, because ASan is slower. The plain runs' ranges were not repeated under it.
- **An attacker who rewrites a mapped file while it is open:** a `MAP_SHARED` file truncated or rewritten by another process under a live reader is SIGBUS, or bytes changing under a borrow. That is a contract of the mapping (`unsafe.md`) and not something a harness over copies can show.

## State after the pre-tag fixes (branch `claude/supdb-pretag-wal-format`)

Each fix's test fails on `1701c3f` and passes at its commit; the harness rows below were run on a tree at the commit named, from `release/findings/hostile-input/harness` (`cargo build --release` and `--profile plain`), with a `TMPDIR` of its own. The harness drops its call of `Blob::run_walk`, which phase 1 removed, and builds again.

| id | state | test | harness rerun |
|---|---|---|---|
| HM-1 | **fixed** at `55e3aed`, with two tests that held the old contract brought to the new at `3298d91` and `760c549`. Where the walk of a log's frames ends, it looks on for a whole batch of the file's own (two commit frames whose CRCs verify under the file's seed, the second's batch CRC over the frames between them) at or past the sequence reached. One there is damage unless a sector a power cut can lose reaches into the bytes that do not read (a sector wholly inside them, or one holding zeros from where they begin): then the open refuses, in words, with the directory as found. Where such a sector does reach in, the file cannot say whether a power cut or damage left it: the open reads it as before, to the batch before, and keeps the file's bytes under `wal-<id>.aside` first. Under a cipher, the record behind the one that failed its tag (by its length, or by the nonce after its own) is held to the same rule. The look ends at a page of zeros and at a recycled file's last life, so a true torn tail is not read whole. | `tests/durable.rs`: `a_changed_byte_inside_the_log_is_refused_as_damage_and_not_read_as_a_tear` (plain, `_in_one_file`, `_under_a_cipher`: every bit of every byte of a batch in the middle, refused with the files as found; the same change in the last batch reads as a tear), `a_lost_sector_inside_the_log_with_a_batch_behind_it_reads_as_a_tear_and_is_set_aside`; `src/db.rs` `wal_frames`: `the_look_past_a_torn_tail_stops_at_zeros_and_at_a_last_life`, `a_lost_sector_reaches_the_bytes_that_do_not_read_by_its_shape`. On `1701c3f` the three stores open at bit 0 of the batch's first byte, and nothing is set aside. Five mutants of the rule (no zero-page stop, the last-life stop at the first frame, no zero-sector rule, no whole-sector rule, a refusal whatever a lost sector explains) each fail a test. | `walhead 0 512`: 504 opened at an earlier state before, **0** after (511 refused, 1 opened whole); `walhead-onefile`: 504, **0**; `walhead-cipher`: 504, **64**, which are bytes 8..71: the sealed header's wrapped key (8..67, `crypto.md`'s low "two header shapes", below) and the first record's length (68..71, a record with none before it to say which nonce follows). `store 0 3000 wal`: 805 before, **139** after, 104 of them with a truncation (a torn tail, read as one) and 35 over bytes a lost sector may explain (opened at the batch before, the file set aside); `cipher 0 3000 wal`: 899, **179** (112 truncations); `onefile 0 3000 wal`: **139** (104). Whole stores: `store 0 3000` 29 at an earlier state (22 truncations), `cipher 0 3000` 28 (16), `onefile 0 3000` 47 (29). 0 failures in every run. |
| HM-2 | **fixed** at `2922a4b`. A run of no bytes reads as nothing in every reader: `Blob::verify` answers it on the arm that refused it, and `with_extent`, `run_slice` and `plan_exts` on the arm a block not found takes -- the test found the second cause, the last key of no values naming the block the writer never wrote ("an extent names block N but the table has N"). Files already written read as they are; the writer is unchanged. | `tests/segwriter.rs`: `a_key_with_no_values_and_nothing_inline_reads_in_every_reader` (4 KiB and 64 KiB blocks, compressed and not; the mapped `Blob`, the copying `Blob` and `SparseBlob` against what was written and each other). Red on `1701c3f`: "a partial block read needs per-chunk checksums". | `HOSTILE_ONLY_SHAPE=1 ./target/release/hostile pristine`: 3 errors before, **0** after; every shape alone, **0**. `./target/release/hostile pristine` (all six in one process, release and plain): shape 1 **0**; shape 4's 178 (HL-4, the process-wide checksum switch) remain, the guarantees session's. |

The browser reader's side of `format.md` F13 is fixed at `7c5359b` (`format.md`).

The gate on `760c549`, each group on its own with a `TMPDIR` of its own (`sh scripts/check.sh GROUP`): build, test, stride, onefile, lint, wasm, bench and lists all passed. Past the gate's ranges, `sh release/findings/hostile-input/fuzz-long.sh cipher 24 1024 50 3` and `... onefile 24 1024 50 3`: 20 blocks ok of 20 each, 57,705 chunks decrypted summed over the cipher's blocks.

### HM-1 after the review of `1701c3f..e42cd881`

The review found that the lost-sector rule refused two states a power cut leaves (a recycled log whose first sector kept the last life's bytes; under a cipher a record length cut by a sector's edge), and four holes. The rule is replaced (`47c0891`): a plain log's header kind takes a bit (`WAL_SYNCED_EACH`, kinds 0x14 to 0x16) where the file was begun under `SyncPolicy::Always`, and only there is a whole batch behind bytes that do not read refused as damage; elsewhere, and in every sealed log, the open reads to the batch before, keeps the file's bytes (plain), and says so (`Db::log_read_short`, `160400b`). The open keeps the bit true before it writes (`Wal::settle_each`). The look past the walk's end checks the batch after the commit frame it stopped at, walks zeros, is held to a work budget, and under a cipher walks on past records below the sequence and past records that fail (`76b80b9`, `305851e`). The copy is written under a temp name and renamed, a second event takes a name of its own, and an open that cannot keep it refuses with nothing cut (`160400b`).

Harness at `305851e` (release build, `HOSTILE_WHY=1`; "said" is an earlier-state open whose store's `log_read_short` named the file):

| run | earlier-state opens | truncations (a tear) | said | not said |
|---|---|---|---|---|
| `walhead 0 512`, `walhead-onefile 0 512` | 0 (511 refused, 1 whole) | | | |
| `walhead-cipher 0 512` | 504 | 0 | 440 | 64: bytes 8..71, the sealed header's wrapped key and the first record's length, with no record before it to name a nonce |
| `store 0 3000 wal` | 104 | 103 | 0 | 1: damage in the last batch, nothing behind |
| `onefile 0 3000 wal` | 104 | 104 | 0 | 0 |
| `cipher 0 3000 wal` | 899 | 157 | 727 | 15: 5 in the sealed header's wrapped key, 4 in the last record, 6 that took a record's whole head (its length and its nonce's prefix), which no look short of a blind one past every recycled tail can pass |
| `store 0 3000`, `onefile 0 3000` | 22, 30 | 22, 29 | 0 | 0, 1 (the last batch) |
| `cipher 0 3000` | 160 | 21 | 136 | 3: 1 header, 1 last record, 1 record head |

Classified against the pristine log's record boundaries, read in the clear from their length words (`HOSTILE_KEEP`). `pristine`: shape 1 0 errors; shape 4's 178 remain (HL-4).

The gate on `9060084`, each group on its own with a `TMPDIR` of its own: build, test, stride, onefile, lint, wasm, bench and lists all passed. Past the gate's ranges, `fuzz-long.sh cipher 24 1024 50 3` and `... onefile 24 1024 50 3`: 20 blocks ok of 20 each, 57,656 chunks decrypted over the cipher's.

#### What the crypto session's sealed header will do to the cipher cases above, predicted before the merge

The crypto pass's header is 76 bytes (the file's id in the clear, the key wrapped as of id and kind), refuses every changed header byte, and reads another file's genuine header as empty whatever `recycle_wal` says. Against the earlier-state opens nothing said in `cipher 0 3000 wal` and `walhead-cipher 0 512` at `305851e`:
- **In the header's wrapped key (5 of the 15; in `walhead-cipher`, bytes 8..67):** refused. A changed byte there fails the key's unwrap or the header's own check, and no longer reads as an empty log.
- **The first record's length (`walhead-cipher` bytes 68..71, 4 cases):** these offsets are header bytes under the 76-byte header, so they are refused too. The same shape moves to bytes 76..79, the new first record's length, with no record before it to name a nonce: still opened at an earlier state with nothing said, 4 cases. So `walhead-cipher`'s 64 not said should become 4, and its refusals rise by 60.
- **In the last record (4 of the 15):** unchanged. A torn tail with nothing behind it opens at the batch before, with nothing said.
- **A record's whole head gone, length and nonce prefix (6 of the 15):** unchanged by the header rule. Nothing names the next record without a blind look.

The harness's mutations fall at fixed offsets of whatever file a seed picks, so after the header grows by 8 bytes the seeds land on other bytes. The counts by kind are the prediction, not the case-by-case list.

### The sealed log's states, after the merge with the crypto pass (`5074b59d`, `e6fc86bb`)

Every state a sealed log file can be in at an open, and the answer. "Read short and said": the open reads to the batch before and names the file in `Db::log_read_short`, `kept: None` (a store under a cipher keeps no copy, its directory holding only names the vault classes). "Read as empty" and "a tear": opened, nothing said. A refusal leaves the directory as found. Under a cipher the header says nothing of how the frames were synced, so no sealed state is refused as damage by that rule (`WAL_SYNCED_EACH`), whatever the policy.

| state | answer | words, or signal | held by |
|---|---|---|---|
| no file, or a file of no bytes | read as empty | | the crash windows of a rotation (`tests/durable.rs`) |
| first sector all zeroes | read as empty, **not said**: the sector held the key, so nothing behind it can be opened; in the clear a commit that verifies behind it is set aside and said. A probe over forty acknowledged commits on the live sealed log opened with none of them and nothing said. Open in `ROADMAP.md` | | `a_store_just_created_opens_after_a_power_cut_loses_its_logs_unsynced_header_under_a_cipher`; an older file zeroed before a chained one is refused (`a_zeroed_older_log_file_before_a_chained_one_is_refused_as_damage_under_a_cipher`) |
| shorter than the 76-byte header, a prefix of the sealed name | read as empty (`Sealed::Torn`) | | `a_log_cut_anywhere_opens_as_the_commits_before_the_cut` |
| a byte of the name changed, or a prefix that is not the name's | refused | "not this store's log" | `a_changed_byte_in_a_logs_header_is_refused` |
| byte 7 no kind of a sealed log's, the synced-each kinds 0x14..0x16 among them | refused, by the same route: `wal_kind_named` reads no kind, `Wal::sealed` refuses (`Wal::begin` never writes the bit in a sealed header) | "not this store's log" | the same, its byte-7 loop |
| byte 7 another kind, the id or the wrapped key changed | refused | "does not open under the store's key as what it says" | the same |
| a header the store wrote for another file (a rotation's crash state, `recycle`) | read as empty (`Sealed::Another`), whatever `recycle_wal` says | | `a_loose_log_chained_in_place_opens_either_side_of_the_write`, `a_recycled_log_under_a_cipher_holds_what_was_committed_and_no_more` |
| a record fails its tag, nothing of the file's opens behind it | a tear | | `a_log_cut_anywhere_opens_as_the_commits_before_the_cut` |
| a record fails, and the first record behind it that begins a batch begins it at the sequence the file applies from or below | **read past**: what failed held only covered sequences; the walk goes on from that record, and nothing is said, nothing having been read short. Records behind that begin no batch (the rest of a write sealed as several) are passed over | | `a_sealed_log_with_a_covered_record_changed_reads_past_it`, `a_changed_record_of_a_covered_write_sealed_as_several_is_read_past`; in the clear the same rule, by the whole batch the look finds, under `Always` too, where it refused (`a_plain_log_with_a_covered_batch_changed_reads_past_it`) |
| a record fails, and a record of the file's behind it (along the chain of lengths, or by a nonce of the same open past the last's) holds a whole batch past the sequence reached | read short and said | `Db::log_read_short` | `a_changed_byte_inside_a_sealed_log_reads_to_the_batch_before`, the second half of `a_sealed_log_with_a_covered_record_changed_reads_past_it` |
| the look behind a failed record past the work a log's own tail asks (4x the file and 1 MiB) | refused | "the log's bytes past its end do not read in the work a log's own leaves" | `vault::tests::the_records_behind_a_failed_one_are_walked_and_the_work_is_bounded` |
| a record that opens holds a sequence at or above the slot's floor and below `from` | refused (`Wal::overlap`), wherever the walk reads it, a walk resumed past a failed record included | "the log holds two histories of the store" | `a_retired_log_put_back_from_another_history_is_refused` |
| a sequence missing among those the file applies | refused | "wal sequence gap: a durable record is missing" | the walk a plain log's frames take too: `tests/db.rs` `a_loose_rotation_syncs_nothing_and_a_gap_at_its_boundary_ends_the_log` |
| a frame of a kind this release does not read, in a batch that verifies | refused, `Unsupported` | "a newer release's log" | `src/db.rs` `a_frame_of_a_kind_this_release_does_not_read_is_judged_by_its_batch` |

The README's log paragraph and its list under a cipher say this table.

### What stands behind a plain log's tail, after the second review of `e42cd88..0989e326`

The second review's HIGH: a caller's key or value is written into the log verbatim, and a file's CRCs were seeded by its small public id over an unkeyed CRC-32C, so 42 bytes in a value read as a whole batch of the file's own. Under `Always` the look refused an honestly crashed store over them, and under the default options a store closed cleanly, where a recycled file's last life held them. A plain log file begun now carries a salt in its header (`WAL_SALTED`, kind bit 0x20), drawn where it is begun and again where it is recycled, under a CRC of its own beside the kind, and its frames' CRCs are seeded by the salt and the id. The salt is no secret from whoever can read the directory: the model is hostile values, not a hostile filesystem, which a cipher answers.

Each way bytes can come to stand behind where a plain log's walk ends, and what the open does with them. "The bit": the header says each frame was synced before the next was written (`WAL_SYNCED_EACH`, a file begun under `Always`), in a salted header. "No bit": any other plain file, a file from before the salt among them, whatever its kind says. "Said": read to the batch before, the file's bytes kept under `wal-<id>.aside`, and named by `Db::log_read_short`.

| what stands behind | under the bit | without it | held by |
|---|---|---|---|
| this life's frames, a whole batch behind bytes that do not read | refused as damage: no power cut leaves it, the frames each synced before the next | said: a power cut can keep a later page and lose an earlier one | `a_changed_byte_inside_the_log_is_refused_as_damage_and_not_read_as_a_tear` (and `_in_one_file`), `a_lost_sector_inside_the_log_with_a_batch_behind_it_reads_as_a_tear_and_is_set_aside`, `the_logs_header_says_how_its_frames_were_synced_and_the_open_keeps_it_true` |
| the same, the length word or kind of the commit frame before the batch behind changed | refused: the batch is found 21 bytes past a frame the walk passed (item 10) | said | `tests/db.rs` `a_flipped_byte_anywhere_in_a_batch_is_damage_before_a_whole_batch_and_a_tear_in_the_last` |
| this life's frames behind bytes that held only what the manifest covers | read past, nothing lost, nothing said | the same where salted; in a file from before the salt, said, never read past | `a_plain_log_with_a_covered_batch_changed_reads_past_it`, `wal_frames::the_walk_reads_past_a_failed_batch_only_under_a_salt` |
| a recycled file's last life's frames | no frame verifies under this life's salt: a tear, nothing said, the look reading to the file's end | the same where salted; from before the salt, the look stops at two of the last life's commit frames by their shape | `a_recycled_log_opens_whole_and_its_damage_is_refused_under_always`, `_reads_short_under_every_n`, `wal_frames::the_look_past_a_torn_tail_walks_zeros_and_stops_at_a_last_life` |
| pre-written zeros, or a value of zeros | walked as any byte: no frame verifies, a tear | the same | `a_changed_byte_beside_a_value_of_zeros_is_refused_as_damage`, `wal_frames::the_look_past_a_torn_tail_walks_zeros_and_stops_at_a_last_life` |
| a caller's value made to read as a whole batch, in a torn commit or a last life | no seed a value's writer can compute: nothing found, a tear, never refused | the same where salted; from before the salt, said, never refused, never read past | `a_value_that_holds_a_forged_batch_in_a_torn_commit_does_not_refuse_the_store`, `a_last_lifes_value_that_holds_a_forged_batch_does_not_refuse_a_store_closed_cleanly`, `a_log_from_before_the_salt_opens_and_its_damage_is_never_refused` |
| bytes made to spend the look's work (forged anchors, a run of short frames each anchor jumps into) | every frame walked is charged; the look stops once its budget is spent, and the file is said, never refused | the same | `forged_anchors_that_spend_the_looks_budget_do_not_refuse_the_store`, `wal_frames::a_spent_look_reads_short_and_says_so`, `wal_frames::the_look_past_a_torn_tail_is_bounded_and_takes_any_sequence` |
| a recycled file's old header, which a power cut that lost the header's write leaves over this life's frames, its own bit set | under the old salt and this file's id no frame of either life verifies: a tear, never refused | the same | `a_recycled_logs_lost_first_sector_under_a_policy_that_batches_its_syncs_opens` |
| a first sector of zeroes, anything behind it | read as empty, said: the salt is gone with the sector, and nothing behind can be verified (open: `ROADMAP.md`) | the same | `a_lost_first_sector_over_frames_that_verify_is_set_aside_and_not_cut`, `frames_behind_a_lost_first_sector_are_dropped_as_unsynced` |
| a header whose kind, salt or their CRC changed | refused: every header write lands inside the first sector, so a header that fails its CRC is damage, never a tear | the same | `tests/db.rs` `a_flipped_byte_anywhere_in_a_batch_is_damage_before_a_whole_batch_and_a_tear_in_the_last` (offsets 7 to 19) |
| frames in the file the log ended at a loose boundary in, or in the files after it, and runs of ordered ingest past a log read short | no loose boundary is met, a file begun under `Always` being chained; a run past a log read short (a look that spent its work) is kept and said | kept and said before the cut or the removal (item 5) | `tests/db.rs` `a_loose_rotation_syncs_nothing_and_a_gap_at_its_boundary_ends_the_log`, `a_run_past_a_log_read_short_is_kept_and_said` |

The price of the look where nothing is wrong (the second review's nit): under a salt the look reads past a recycled file's last life to the file's end at every open whose walk ends before it. `release/findings/hostile-input/harness`, `cargo build --release`, then `./target/release/hostile walscan 0 9`: a store under the default options driven until its live log is a recycled file (33,685,504 bytes, 27,920 of them this life's), closed, and opened nine times; the median printed. Paired against the same binary with the look taken away (`if false &&` on the look in `Wal::replay_frames`), three alternated pairs, one sitting: with the look 106.7, 88.3 and 98.4 ms, without it 100.1, 104.8 and 85.4 ms. Unresolved: the scan's cost is inside the open's spread in this shape, and no verdict is drawn from one sitting.

#### The harness on the merged head, beside the prediction (`8bad2bba`)

`release/findings/hostile-input/harness`, `cargo build --release`, `HOSTILE_WHY=1`, a `TMPDIR` of its own; "said" is an earlier-state open whose store's `log_read_short` named the file, a truncation is a tear. Classified against the pristine log's record boundaries (`HOSTILE_KEEP`).

| run | earlier-state opens | with a truncation | said | not said, no truncation |
|---|---|---|---|---|
| `walhead 0 512`, `walhead-onefile 0 512` | 0 (512 refused: the header's kind, salt and CRC included) | | | |
| `walhead-cipher 0 512` | 436 | 0 | 436 | **0**: predicted 4 (the first record's length at 76..79); those are said now, the failed record's own nonce looked for (the second review's item 11). The 76 header bytes refused, as predicted |
| `store 0 3000 wal`, `onefile 0 3000 wal` | 104, 104 | 104, 104 | 0 | 0 (at `305851e`: 1, damage in the last batch) |
| `cipher 0 3000 wal` | 902 | 113 | 785 | 4, all in the log's last record (bytes 7800..7989, nothing written behind it): tears, predicted unchanged. The 5 in the header refused, as predicted; the 6 that took a record's whole head, predicted unchanged, are said |
| `store 0 3000`, `onefile 0 3000` | 22, 29 | 22, 29 | 0 | 0 |
| `cipher 0 3000` | 165 | 20 | 144 | 1, the last record (seed 813) |

0 failures in every run. `pristine`: 18 cases, 0 errors, shape 4's 178 gone with the process-wide checksum switch (HL-4, the guarantees session).

The gate, each group with a `TMPDIR` of its own: build, test, stride, onefile, lint and wasm passed at `43ad2ffb`; bench failed there on the suite's own count of a log's frames past an eight-byte header, and passed with lists at `8bad2bba`, which changes that test alone. Past the gate's ranges, `fuzz-long.sh cipher 24 1024 50 3` and `... onefile 24 1024 50 3` at `8bad2bba`: 20 blocks ok of 20 each, 57,688 chunks decrypted summed over the cipher's.
