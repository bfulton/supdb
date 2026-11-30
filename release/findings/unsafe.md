# `unsafe` in `src/`: what each site relies on, and what checks it

Audited at `98e4e8f4`, 2026-11-28, between 09:20 and 11:30 UTC (and a rerun of Miri's timeouts after), on a machine of its own. Read-only to the engine. The nightly toolchain (`rustc 1.102.0-nightly`, `miri 0.1.0 (c82ce15637 2026-11-27)`) was used for Miri and ThreadSanitizer only, outside `sh scripts/check.sh`. `rust-toolchain.toml` and every script are unchanged. Nothing in the repository refused the nightly: `cargo +nightly` outranks the file, and `scripts/toolchain.sh`'s check runs only where a script calls it.

`grep -n '\bunsafe\b'` finds 470 occurrences in `src/`: 198 in `src/db.rs` and 272 in the other files. Two of those are not code (a doc comment at `lib.rs:86`, a string at `zselect.rs:4597`). That leaves:
- 399 `unsafe { }` blocks;
- 40 `unsafe fn`;
- 28 `unsafe impl`, every one `Send` or `Sync`;
- 1 `unsafe extern "C" fn` type;
- no `unsafe trait`.

68 are in test modules. No lint asks for SAFETY comments or forbids `unsafe` anywhere (there is no `unsafe_code`, `unsafe_op_in_unsafe_fn` or `undocumented_unsafe_blocks` setting). Even so, nearly every block carries a SAFETY comment.

Every site's row (what it does, the invariant, where it is established, whether anything checks it) is in two inventories beside this file:
- `unsafe/inventory-db.md`: `src/db.rs`, about 60 rows grouped by mechanism;
- `unsafe/inventory-rest.md`: every other file, by file.

The findings below are the sites where the invariant is not held by anything that runs. US-0 to US-7 and US-9 were checked against the code for this file, and US-0, US-1 and US-9 were run. US-8's list is taken from the inventories as they give it.

**No length or offset from the file reaches `unsafe` code unchecked.** Each path from file bytes into an `unsafe` block was traced and found bounded first:
- the run file's record slice (`db.rs:13322`, bounded by verified markers);
- the ordered index's heads (`ordindex.rs:557-563`, `checked_mul` and an exact fill);
- the LZ4 group decoder (`zlz4.rs`: every unchecked read and write sits behind a check on the group's lengths);
- extent counts into `flatindex.rs:734`;
- the block table count into `flatindex.rs:3883`;
- the envelope header into `crypt.rs:756`/`979` and `pager.rs:1623`;
- the one-file store's extents into its mapping (`onefile.rs:1280`, `base + cap <= end` in `adopt`).

The hostile-input harness (`hostile-input.md`) agrees. Across more than 100,000 mutated segments and stores, every panic, large allocation and misread it found was in safe code. Built under AddressSanitizer, 22,410 of those cases gave no ASan report.

## Findings

| id | sev | finding | where | proposed fix |
|---|---|---|---|---|
| US-0 | **high** | **Miri finds undefined behaviour in the memtable's put index, on every growth of it.** `MemTable::rebuild_index(&self, old: &Index, rd)` builds a table twice the size and swaps it in. Then, while `old` is still a live, protected `&Index` argument, it turns the same allocation into a `Box` (`Box::from_raw`, pushed onto `retired`) and calls `reclaim`, which frees it at once when no reader is pinned. Stacked Borrows rejects the `Box::from_raw` (a unique retag under a protected shared reference). Tree Borrows rejects the free (a deallocation under a protected reference). The caller (`index_insert`) never reads `old` again, so nothing misbehaves today. But a reference argument is `dereferenceable` for the whole call, and this one dies inside it. This is not driven by input: any table that grows its put index takes this path. 3 of the 5 `db::put_index` tests reach it (the fourth timed out, the fifth passed). | `src/db.rs:19841-19862` (`rebuild_index`), called from `index_insert` at `19807-19812` | Read `old.slots.len()` and clone `old.slots.src` before the swap, and pass the old table as the raw pointer `self.index.swap` returns, never as `&Index`. Keep `Box::from_raw` and the free away from any live reference. Run `db::put_index` under Miri in CI (it is pure apart from `blocks::alloc`'s anonymous mappings, which Miri supports). |
| US-1 | medium | **The shared table's sequence lock copies a value with plain loads and stores while another thread writes it: a data race, which the Rust memory model calls undefined behaviour.** `lean_overwrite` and `rewrite_in_place` write a value's bytes with `copy_nonoverlapping` under the record's lock word. `lean_read` copies the same bytes with a plain copy between two readings of the word, and keeps the copy only where the word did not move. ThreadSanitizer reports 8 data races on exactly these pairs, in `db::shared_table` (2), `tests/share.rs` (3) and `tests/shared.rs` (3), while every test passes. The protocol is sound on hardware, and the torn copy is thrown away. But a plain read racing a write is UB in the model, so the compiler is entitled to assume it does not happen. | `src/db.rs:21289` (`lean_overwrite`), `src/db.rs:21036` (`rewrite_in_place`), against `MemTable::lean_read` (`read_live_lean`) | Copy the value with relaxed atomic loads and stores of words and bytes (`AtomicU64`/`AtomicU8` views of the block, which is what `atomic_memcpy` and crossbeam's `AtomicCell` do), on both sides. Keep the lock word's fences as they are. Run `release/findings/unsafe/tsan.sh run shared` until it reports no race. |
| US-2 | medium | **Two safe public functions run AVX2 or AVX-512 code on the caller's word that the CPU has it.** `decompress_in_flat_on(isa, ..)` and `decompress_more_flat_on(isa, ..)` are safe `pub fn`s that call the `#[target_feature(enable = "avx2"/"avx512f")]` loops for whatever `FlatIsa` they are handed. Their doc says the CPU "must have" it, and nothing checks. On a CPU without the feature, safe code reaches undefined behaviour, in practice an illegal instruction. The module is `#[doc(hidden)] pub mod zlz4`, and its one outside caller is `bench/examples/zdecode.rs:209-222`, which passes `Avx512` unconditionally. The machine here has AVX-512, so the failure was not shown. | `src/db/zlz4.rs:792`, `907`; the loops at `1198`, `1218` | Make both `unsafe fn` with a `# Safety` section, or check `is_x86_feature_detected!` inside and fall back to `flat_isa()`. |
| US-3 | medium | **Shared references are made over memory other threads write without atomics.** Nothing at the type level holds the conditions these rely on:<br>- `Slab::peek_shared` returns `&MemEntry` while the entry's claimant writes its non-atomic fields (`hash`, `key_off`, `klen`) through raw pointers (`db.rs:21523`, `21594`). Its SAFETY comment rests on "the caller reads only the atomic", which the signature does not enforce.<br>- `rec_word64`/`rec_word32` make `&AtomicU64`/`&AtomicU32` out of a `&[u8]` that other threads change atomically: a shared `&[u8]` over bytes that change. Alignment is checked only by `debug_assert`.<br>- `MemTable`'s hand-written `Send`/`Sync` let writer-only `UnsafeCell`s be mutated through `&self`, and only the call graph keeps a non-writer thread out.<br>- `lend_asked_map` makes one `&[u8]` over a paged mapping's whole range while pages are filled and given back. Its comment says it is "sound by what is read through it and not by its type".<br>None of this was observed misbehaving, and TSan reported no race at these sites. It is UB by the aliasing model, not by any run. | `src/db.rs:18102-18111` (`peek_shared`), `19045-19060` (`rec_word64/32`), `17081-17082` (`MemTable` Send/Sync); `src/bytes.rs:586` (`lend_asked_map`) | Give `peek_shared` a return type that exposes only the atomic, such as `&AtomicU32` or a projection, never `&T`. Build `rec_word*` from a raw pointer into the block, never from a `&[u8]`, and make the alignment a hard `assert!` (once per record, off the hot path) or a type. For `MemTable`, put the writer-only cells behind a token only the writer holds (`&mut WriterToken`). For `lend_asked_map`, lend by the page asked for. |
| US-4 | low | **`prefetch_lines` is a safe function that does pointer arithmetic outside the allocation.** It calls `ptr.add(off)`, which requires both pointers in bounds. `prefetch_span` hands it `ptr.wrapping_sub(lead)`, up to 63 bytes before the buffer. Other callers (`db.rs:25223-25224`, `zfile.rs:2961`, and `ask_record` at `db.rs:21113`, which reaches up to `REC_HDR + klen + 2*CHUNK_HDR + LEAN_AHEAD`) pass spans that can run past a block's end. This is UB by `add`'s contract. A prefetch faults on no address, so nothing happens on hardware. | `src/db.rs:25498-25518` (`prefetch_lines`), `25424`, `21113`; `src/db/zfile.rs:2961` | Use `wrapping_add` inside `prefetch_lines`. It is already a hint, so it needs no in-bounds pointer. |
| US-5 | low | **`MmapBytes::open` is safe and public, and a file another process truncates or rewrites under it is SIGBUS, or bytes changing under a live `&[u8]`.** Its SAFETY comment states the contract ("the file must not be truncated underneath the mapping"), and nothing enforces it. The store's `LOCK` is advisory (`flock`). The same contract stands behind the WAL's, the run's and the ordered index's mappings (`db.rs:10202`, `13322`, `14211`, `15852`, `21752`), `vault.rs:1859`/`2943`, `pager.rs:1187` and `onefile.rs:1280`. This is the standard memory-mapping trade, and supdb never shrinks a file it names ("a file a store names never changes"). | `src/bytes.rs:496-503` | Document the contract on `MmapBytes::open` and in the crate docs ("a mapped file must not be truncated or written by anyone while a reader holds it"). Optionally, make it `unsafe fn open` as `memmap2::Mmap::map` is, keeping a safe `open` for the store's own files behind the `LOCK`. |
| US-6 | low | **The wasm host ABI's `u32` offset reaches JavaScript signed.** `supdb_host_read(off: u32, ptr: *mut u8, len: u32)` is answered by `(off, ptr, len) => cache.readInto(off, ..)` in `openSyncHandle`, `openCached` and `openSparse`, with no `>>> 0`. An offset or pointer at or past 2 GiB arrives negative, and the read fails rather than misreading. That breaks the rule "a wasm `u32` arrives in JavaScript signed: normalize to unsigned at the boundary". Separately, the exported `extern "C"` functions trust their pointer and length arguments wholly. They are the ABI, and JavaScript is the trusted caller. | `web/supdb.mjs:370`, `412`, `613`; `src/wasmapi.rs:49-52`, `202-801` | Use `off >>>= 0; ptr >>>= 0; len >>>= 0` in each `supdb_host_read`. Say in `wasmapi.rs` that every export's pointer and length must be what the module handed out. |
| US-7 | low | **Two crate-private safe functions take raw ownership.** `ZCell::keep(p: *mut ZFile)` stores a pointer that `Drop` later frees with `Box::from_raw`. The `RetiredZ`/`RetiredForm`/`RetiredSnap` and `Op`/`WriterOp` wrappers are tuple structs built in safe code, and their `Drop` frees or dereferences the pointer they hold. Wrapping one pointer twice is a double free, and only the call sites prevent it. Today's callers are correct. | `src/db/zfile.rs:6507`, `6534`; `src/db.rs:27970`, `28269`, `28277`, `29838`, `29853` | Make the constructors `unsafe fn` with the ownership stated, or take a `Box<ZFile>` and convert inside. |
| US-8 | low | **Invariants checked only by `debug_assert!`, so release builds check nothing:**<br>- `Slab::get` (an id past what was pushed gives `&T` to memory not yet written);<br>- `Slab::push`;<br>- `Lend::lend`;<br>- `Reader::state` (a `&State` tied to `&self`, not to the pin);<br>- the pin before a paged lend (`Paged::ensure`, `PINS > 0`);<br>- `Stream`'s `Sync` and its ring;<br>- `ordindex.rs:985`; `flatindex.rs:221`; `blocks.rs` `regrow`'s preconditions.<br>The tests run them all under `--profile checked`. | `src/db.rs:18156`, `18185`, `31760`, `55761`; `src/db/pager.rs:2077`, `2392`, `2531`; the rest as listed | Where a check is one compare off the hot path, make it `assert!`. Otherwise leave it, and say in the SAFETY comment that the checked profile is what holds it. |
| US-9 | low | **The store's own threads outlive the test that made them.** ThreadSanitizer reports 4 thread leaks: the `go_away` thread (`db.rs:52145`, from `Db::create`) and the upkeep thread (`db.rs:56268`, from `hand_over_upkeep`), in `tests/share.rs` and `tests/jobs_mapped.rs`. This is not memory unsafety. It means a `Db` dropped at a test's end leaves threads that were not joined. | `src/db.rs:52145`, `56268` | Check that `close` and `Drop` join both. If they are detached by design, say so where they are spawned. |

## State of the mediums (branch `claude/supdb-pretag-unsafe`, off `1701c3f`)

| id | state | commits | held by |
|---|---|---|---|
| US-1 | fixed | `ad49547` (the copies), `e77f8ae` and `c61dbe2` (their shape and price), `162bba5` (what holds it), `5098dfce` (the copy in assembly on x86-64), `531473de` (tsan in CI), `04bf77a6` (the in-place test), `98ca43bc` (the cost probes) | ThreadSanitizer: the races before, none after, and `sh scripts/check.sh tsan` with its red input, in CI; `tests/source.rs` on the four sites; the copies' alignment asserted in a checked build; a test of the copies and one of their cut; the in-place test, red under a read that skips the recheck; the cost probes of the shared read and update, red under a cost in the copy |
| US-2 | fixed | `d6db7c3` | a test of the fallback against every CPU's widest ISA, red under a mutant; the loops are `unsafe fn` |
| US-3 | fixed, all four sites | `aff4be0` (`peek_shared`, `rec_word*`, the writer's key), `ae67a47` (`lend_asked_map`), `c61dbe2` (`rec_word*` inline again) | types: each old misuse no longer compiles; a test that the key and its proof are neither `Clone` nor `Copy`, which fails to compile under either derive |

### US-1

Four sites, not three. Beside `lean_overwrite` and `rewrite_in_place` against `lean_read`, the reader's copy of a whole chain (`MemTable::copy_chain`, the layered read's and the scans' copy of a rewriting table, `extend_from_slice`) raced the same writers: the baseline's reports name it in `db::shared_table` and `tests/share.rs`. Each of the four now copies by relaxed atomic accesses (`racy_copy_out`, `racy_copy_in`), cut by one function (`racy_cut`): a range under eight bytes a byte at a time, otherwise up to three steps to eight-byte alignment, the words four a turn, and the tail by what remains. The cut depends on the address and the length alone, so both sides make the same accesses and each byte is read at the size it is written. The lock word and its fences are as they were.

ThreadSanitizer, `sh release/findings/unsafe/tsan.sh build` and then `run lib db::shared_table`, `run share`, `run shared` (nightly `rustc 1.102.0-nightly`, 2026-11-27):

| target | at `1701c3f` | at `ad49547` |
|---|---|---|
| lib `db::shared_table` | 36 passed, 2 data races (`rewrite_in_place` against `copy_chain`, `lean_overwrite` against `lean_read`) | 37 passed, no report, exit 0 |
| `share` | 21 passed, 3 data races (`lean_overwrite` via `Reader::write_shared` against `lean_read` via `read_live_lean`, and against `copy_chain` via `emit_unsealed` and `scan_merged`), 2 thread leaks | 21 passed, no data race; the 2 thread leaks (US-9, `go_away` and the upkeep thread), exit 101 |
| `shared` | 14 passed, 3 data races (the same pair) | 14 passed, no report, exit 0 |

At `cd93448b`, after the copies' last change, the three targets again report no data race: lib `db::shared_table` 38 passed, no report; `share` 21 passed, the 2 thread leaks alone; `shared` no report in three runs of three. A fourth `shared` run, made while qemu's `cross-arm` ran beside it, failed one test's premise and no check of a value: `handles_overwrite_in_place_beside_reads_and_scans_and_every_value_is_whole` asks that more than half of its 180,000 puts overwrite in place, and that run made 89,223. Natively, ten runs at `1701c3f` made 164,473 to 178,000 and ten at the head 165,065 to 178,000, a temporary print beside the assert: the same distribution, and the bound a slowed host can reach.


**Priced.** The functions the count is expected to move are the four copies' callers: `Reader::read_shared_records` (where `MemTable::lean_read` inlines, `read_live_lean`), `MemTable::lean_overwrite` (inlined into `Reader::write_shared` and the suite's `rmw`), `MemTable::rewrite_in_place`, `MemTable::copy_chain`, and the C library's `memcpy`, which each of them called and none does now. A store with no shared table takes none of these copies: the plain table's reads lend its values where they lie.

Counted by callgrind, `valgrind --tool=callgrind --collect-atstart=no --toggle-collect='point_ops::PHASE' target/release/examples/point_ops supdb-heldsharedbig 100000 1 zipf 1` at `1701c3f` and at `c61dbe2`, and the threaded mixes of `supdb-heldnoframes` at 300,000 keys toggled on `<supdb_bench::engines::SupdbSharedWriter as supdb_bench::engines::ThreadWriter>::rmw`:
- `phase_reads_dirty` (12,848 copies by `lean_read` in 16,666 reads): +15.1 instructions a read, about twenty a copy over the C library's;
- `phase_reads_clean`, which copies nothing (its reads end in segments): +2.0 a read, `Reader::read_shared_records`' layout;
- `phase_updates` (8,533 in-place rewrites in 16,666 updates): +16.3 an update;
- the threaded read-modify-write: +45.8 an operation (7.2 million).

A hundred-byte value is thirteen loads and thirteen stores of words where the C library makes four vector moves, and no atomic copy is vectorised; what is left above that floor is the cut's control, about thirty instructions a copy. Two shapes before it were dearer: a word a turn with the room tested at every step cost +29.9 an update (`ad49547`), and four words a turn with the same tests +21.8 an update and +59.6 an `rmw`.

Timed, base `1701c3f` against `c61dbe2`, alternated, two sittings with the order swapped, the machine to itself (06:53 to 06:59 UTC, 2026-11-29), `sh release/findings/unsafe/pair-shared.sh BASE_BENCH HEAD_BENCH OUT` then `python3 -I release/findings/unsafe/read-pair.py OUT` (Mops/s, each binary's median of 30 reps a sitting; the last column the runs head won of 20; `read-pair.py OUT reps` prints every rep). Both binaries take the lean path alike, checked first (`SUPDB_THREADED_COUNTERS=1`, `lean=133868` at one thread of `threads-A` and `288401` of `threads-RMW` in each):

```
cell (Mops/s)                 base1    head1    h/b      base2    head2    h/b   wins head (runs, both)
threads-A 1t                  2.440    2.491  1.021      2.387    2.486  1.042   11/20
threads-A 2t                  4.527    4.696  1.037      4.788    4.749  0.992   11/20
threads-A 3t                  7.357    6.932  0.942      7.503    7.244  0.965   8/20
threads-A-uniform 1t          2.406    2.463  1.024      2.497    2.493  0.998   10/20
threads-A-uniform 2t          4.848    4.712  0.972      5.037    4.967  0.986   6/20
threads-A-uniform 3t          7.921    8.739  1.103      8.568    8.744  1.021   13/20
threads-RMW 1t                2.804    3.113  1.110      2.996    2.986  0.997   12/20
threads-RMW 2t                5.472    5.231  0.956      5.643    5.419  0.960   9/20
threads-RMW 3t                8.635    7.976  0.924      8.607    8.608  1.000   8/20
threads-RMW-uniform 1t        2.802    2.768  0.988      2.753    2.771  1.007   10/20
threads-RMW-uniform 2t        5.794    5.901  1.018      5.897    5.886  0.998   10/20
threads-RMW-uniform 3t       10.247   10.453  1.020     10.456   10.401  0.995   9/20
```

No cell is resolved. A rep's spread within one binary is about a fifth (`threads-A 3t` from 5.6 to 8.8 Mops/s), an arm paired against itself read 0.76x to 1.18x on these cells, and the two cells that lean the same way in both sittings (`threads-RMW 2t` 0.956 and 0.960, head ahead in 9 runs of 20; `threads-A 3t` 0.942 and 0.965, 8 of 20) sit inside the tenth CLAUDE.md says one pairing does not resolve, beside cells that lean the other way (`threads-A-uniform 3t` 1.103 and 1.021, 13 of 20). The counts are the deterministic quantity. Two earlier shapes were paired the same way. `ad49547` resolved no cell. `e77f8ae` read `threads-A-uniform` 2t and 3t low in both sittings (0.946 and 0.890, 0.947 and 0.868, head ahead in 4 and 6 runs of 20), which `c61dbe2`'s pairing does not repeat (0.972 and 0.986, 1.103 and 1.021): `e77f8ae` also carried `rec_word*` out of line on the shared write path, which `c61dbe2` inlines again.

### US-2

`decompress_in_flat_on` and `decompress_more_flat_on` narrow the caller's ISA to the widest this CPU runs (`runnable_isa(isa, flat_isa())`), once a call and outside the decode loop: the same bytes and the same refusals under every ISA. The loops behind them (`decompress_in_with`, `decompress_more_with`) are `unsafe fn` whose condition is the CPU's. The engine's own decoders (`decompress_in_flat`, `decompress_more_flat`) pass `flat_isa()`'s answer as they did and reach the loops with no second check, so nothing on the engine's decode path moves. `bench/examples/zdecode.rs` keeps its calls: on a CPU without AVX-512 its `Avx512` rows decode with the widest the CPU has. `db::zlz4::tests::a_flat_loop_the_cpu_lacks_falls_back_to_the_widest_it_has` holds the fallback for each ISA against each CPU's widest (the function takes the CPU's answer as an argument, so a test can hand it a CPU without AVX), and the `_on` decoders to every case's bytes under each ISA. With `runnable_isa` returning the caller's choice, the test fails. This machine has AVX-512, so no run here met a CPU without it.

### US-3

- `Slab::peek_shared` is `Slab<MemEntry>::peek_shared_head`, which lends the entry's head alone, reached by a raw place projection; its one caller (`MemTable::advance_shared`, a shared writer's) read only that. No read path.
- `rec_word64` and `rec_word32` take the word from the block's pointer (`ByteArena::block`) with no slice made over the bytes around it, and the alignment is an `assert!` in every build. Their callers on read paths: `MemTable::copy_chain` and `MemTable::rec_entry` (the layered read and the scans of a shared table). The assert made them too large to inline, and the shared table's write path paid a call each (`c61dbe2` marks them `#[inline]`).
- `MemTable`'s writer-only cells (the arenas' tail, retired and free lists, as one `WriterOnly<ArenaTail>`; the retired indexes; the retired run maps) are `WriterOnly`, reached only with a `Writing`, lent by the store's one `WriterKey`, which the `Db` holds (`create`, `open`, the open's replay). `Slab::push` and `Slab::truncate` take it too. A `Reader`, or a shared table's writer on another thread, has no key, and the compiler refuses the call. A cell's borrow cannot be taken again inside its own: the proof moves into the call. The key and the proof are zero-sized. Write paths only: `MemTable::{write, put, append, delete, append_ordered, new_entry_by, new_put_entry, index_insert, index_insert_at, rebuild_index, reclaim, set_run, commit, truncate_entries, recycle_stream, stream_tail, log_write, copy_key, push_chunk, push_record, push_tomb, push_tomb_chunk}`, `ByteArena::{reserve, reserve_contig, rewind, recycle_below, tail}`, `Db::{append_pinned, put_pinned, delete, commit, commit_staged, commit_direct, leave_direct, seal_live}`, `grow_run_map`, `SegmentWriter::mark_stream`.
- `MmapBytes::lend_asked_map` lends an `AskedRange`, an address and a length that make no reference. A reader takes a slice of the bytes it reads with `AskedRange::span`, an `unsafe fn` whose condition is that no thread writes those bytes while the slice stands. `StrideBody`'s readers are `unsafe fn` with that condition stated, and each caller says why it holds. The read paths it touches are the stride form's: `ZFile::stride_read_all`, `stride_page_check`, `stride_page_asked`, the stride cursor's seek, walk, step and value reads (`ZCursor` over `ZFile::stride_bytes`), the attach (`attach_stride`) and the build's check. The span's check is the slice index's, so the count is expected not to move there. None was counted here (the coordinator counts).

### The review's tail (after the merge at `09ad320`)

An independent review of `1701c3f..75372bc` found no undefined behaviour and nine things to do, each on this branch after the coordination branch was merged into it:

1. **Nothing in the gate held US-1** (`162bba5`). Run first, as the review said: with lean_read's or lean_overwrite's copy made a plain `copy_nonoverlapping` again, or `racy_copy_out` cutting on its private buffer's address, clippy at `-D warnings` and every test of the lib, `share` and `shared` passed. Now `tests/source.rs` holds each of the four copy sites to calling its atomic copy and naming no plain one (`the_sequence_locks_copies_are_atomic_on_both_sides`, its red inputs in `a_plain_copy_at_a_sequence_locks_site_fails`), and lean_read's mutant fails it. Each racy access asserts in a checked build that the shared side's address divides its width, and the cut mutant fails four lib tests. `sh scripts/check.sh tsan` (`scripts/tsan.sh`) runs the three targets under ThreadSanitizer, outside the default set. Its verdict is the sanitizer's data-race reports, not cargo's exit, which a thread leak sets too, and it fails on a failed test or a target that ran none. Its red input comes first: a copy of the tree with the lean read's copy made plain, whose lean test reported 4 races at the lean read. On the tree it passed in 5 min 38 s from cold: lib 38, share 21, shared 15 passed, no data race. The copy and the tree take a target directory each: with one, cargo took the copy's build of the crate for the tree's, and the first run read the copy's races as the tree's. It needed a nightly with `rust-src`, which no workflow pinned, so `tests/source.rs` said why no CI job ran it (`CI_NOT_RUN`); CI runs it now, under a dated nightly (below).
2. **`cost-red.sh`'s step K was checked only as an anchor.** `sh scripts/check.sh cost` at `7483fd5` (`deps.sh profile` first, 10:48 to 11:28 UTC): step K's red input read `K| cost: RED`, with `Db::append_pinned` +2.000 and `cost_red_step` +3.000 an op, and then `cost-red: K ok`; every other red input (A, G, V, S, B, U, T, C) ok. The count itself, against the base `scripts/base.sh` gives (`b3a043dc`, C0), ends `cost: RED` by the tracks' functions; the coordinator counts against `c4aebec`. Of this branch's, `zlz4::decompress_more_with` gains +165.860 an op on `read_z` where `decompress_more_flat_on` loses 167.262: the out-of-line function the loop lives in renamed by US-2's split, the probe at -103.4 an op.
3. **The writer's key was sealed by the module, not a type** (`953f332`). `WriterKey`, `Writing` and `WriterOnly` are in `mod writer_seal`, whose private fields only it names. `tests/source.rs` holds the key's constructor to `Db::create` and `Db::open`, once each, and a test's proof to test code, with red inputs for each (`the_writers_key_is_made_where_a_store_is_and_nowhere_else`). `Writing::for_test` is an `unsafe fn`; `MemTable::overwrite` takes the proof; the `Clone`/`Copy` test holds `Default` out. The key's doc says why it is not branded to its store: a key of another store in the same code is held only by a `Db`'s own methods, of their own `Db`; a brand by type would put a lifetime on `Db` and every table it hands out, and one by a store's number would be a compare on every write.
4. **The unsafe fns' bodies were unsafe whole** (`95b3b13`). `unsafe_op_in_unsafe_fn = "deny"` is in `[lints.rust]`. It found seven calls among `StrideBody`'s readers and seventeen in `src/wasmapi.rs`, which only the `wasm` group compiles (the `lint` group passed without them, and `wasm` was red until they were wrapped). Each is wrapped with its reason. `lint` and `wasm` pass.
5. **The copy's time under a second shape**, below.
6. **`check_stride`'s reads under a rested hold** (`7097ce9`): the case it reads under (the build's own output, held whole by the cache until its envelope) is `AskedRange::span`'s own now, cited at each read.
7. **`zdecode`'s rows on a narrower CPU** (`34d1354`): it prints the widest flat loop the CPU runs, and names a row by the loop that ran where the CPU lacks the one asked.
8. **Nits** (`cf97d2f`, and with item 1). The racy copies' `# Safety` name a racing copy of the same start and length. `lean_words` asserts its record's offset a multiple of eight, and `rec_word*` assert on the offset too, with `blocks::ALIGN` and the record words' offsets held at compile time. The point_ops dirty reads count as before to the instruction, 9,320,672, and the updates 2.0 an update fewer. `values_at`'s contract covers the slice it returns, and `pair-shared.sh` fails where a run fails. Not done: `key_cells`' three block lookups for one header, a cost and not a soundness question.
9. **A wrong answer at `1701c3f`** (`2b7ff57`): a store whose log held committed frames, reopened under `shared_writers`, panicked in the open's replay (an index far past the arena's blocks). The replay wrote through the one writer's path into the shared table the open had made. The replay always writes the one writer's table now; under `shared_writers` an empty one is the shared table from the start, and one the replay filled is sealed once the store is made, before any handle can write. `a_log_written_by_one_writer_replays_into_a_store_opened_shared` was red at `1701c3f` and at the head before the fix. It writes under the defaults with nothing sealed, crashes, reopens shared, reads every key, writes one through a handle and reads it, then reads a key after a second open.

**Item 5: a second shape, timed.** `bench/examples/shared_shapes.rs ARM KEYS fixed|mixed REPS`, on `supdb-heldnoframes` at 100,000 keys, three phases through the arm's handle, 99,999 operations each after the first: an in-place update, a read of the keys updated (the lean copy), the handle's read-modify-write. `fixed` is the suite's shape; `mixed` has keys of 16 to 24 bytes and values of 1 to 256, so the cut takes every path. Under callgrind the fixed shape's cut takes one path every time, and the mixed shape's takes the 2- and 4-byte head steps and every tail. Both arms take the lean path alike (236,736 lean operations a rep in each). Base `1701c3f` against `cf97d2f`'s engine, alternated, ten runs of three reps of each binary a sitting, two sittings with the order swapped, 10:46 to 10:47 UTC, the machine to itself. Nanoseconds an operation, each binary's median of 30 reps a sitting:

| phase, shape | base 1 | head 1 | head/base | base 2 | head 2 | head/base |
|---|---|---|---|---|---|---|
| update, fixed | 231 | 223 | 0.966 | 196 | 272 | 1.385 |
| update, mixed | 266 | 272 | 1.023 | 244 | 272 | 1.114 |
| read, fixed | 99 | 93 | 0.945 | 100 | 104 | 1.040 |
| read, mixed | 172 | 194 | 1.123 | 166 | 193 | 1.163 |
| rmw, fixed | 117 | 110 | 0.946 | 117 | 109 | 0.932 |
| rmw, mixed | 170 | 174 | 1.022 | 168 | 177 | 1.050 |

A rep spreads by up to a factor of two within one binary (the mixed read 121 to 278 ns at base, 142 to 259 at head), and the three reps of a run read alike. The mixed read is the one cell that leans the same way in both sittings: head 1.12x and 1.16x, slower in 9 of 10 paired runs and in 7 of 10, about twenty to twenty-five nanoseconds a read. The fixed shape (the suite's) has no direction (reads 0.945 and 1.040, rmw 0.946 and 0.932). The fixed update's two sittings disagree (0.966 and 1.385, head slower in 5 and 8 of 10). The mixed update and rmw lean slower by 2 to 11%, under the tenth one pairing resolves.

Which mechanism the mixed read pays is not separated here. The review named two, and both fit: the cut's branches on the address and the length, which this shape makes unpredictable and the suite's keeps constant; and the copy's stores into the frame's buffer in pieces of up to eight bytes, which the caller's wider loads cannot be forwarded from. This guest has no hardware counters (a Firecracker VM), so neither a count of mispredictions nor of blocked forwarding can be taken. A copy by whole aligned words past the value's ends would remove the branches, but it would race the plain writes of the neighbouring bytes, which is the undefined behaviour US-1 removed. So the cost stood as measured, under the shape that shows it. It was separated without counters and fixed in the third round, below.

### The gate at `cd93448b`

`sh scripts/check.sh GROUP`, each group on its own with a `TMPDIR` of its own, 07:44 to 08:17 UTC, 2026-11-29: build, test, stride, onefile, lint, wasm, bench and lists each `all checks passed`. The fuzz past the gate's ranges (`ZFUZZ_FROM=24 ZFUZZ_TO=524 cargo test --profile checked --test fuzz fuzz_range -- --exact`) passed under `ZFUZZ_CIPHER=1` (203 s) and under `ZFUZZ_ONEFILE=1` (141 s).

Two red inputs held the code's text and were red on the head before it: `scripts/seal-red.sh` named `lend_asked_map`'s old return type (`21277b7`), and `scripts/cost-red.sh`'s step K anchored on the ordered append's old lines (`cd93448`). Each names the new text, and its checks are as they were.

`cross-arm` (`libc6-dev-arm64-cross` was fetched from a second Ubuntu mirror, the first answering 503, and held to the signed lists' SHA256 before `scripts/apt.sh` installed it): of four whole runs at `cd93448b`, three passed every test (628) and one failed `db::cipher_looks::a_close_that_joins_a_merge_holds_nothing_of_the_cache` ("the cache stayed over its budget before the drop": 2,109,440 bytes held against 2,097,152). That run had TSan running beside it on the host. Three whole runs at `1701c3f`, alternated with three of the head's, all passed (624), and the test alone passed ten of ten at each. It is the open close test of `release/findings/flakes.md` ("reproduces under qemu"), in the cipher cache, which this branch does not change. Its cause is not named here, and one failure at the head against none at the base is not a verdict either way.

### The third round: the copy's shape, and what holds it (`28ad85a..f47fe415`)

**The two mechanisms, separated without counters.** `bench/examples/shared_copy.rs KEYS fixed|mixed random|sorted wide|words REPS` replaces `shared_shapes.rs`. It reads the same keys either at random or sorted by the two lengths the cut branches on, so a branch is taken the same way many times running. And it hands each value either to a wide copy (the suite's harness) or to a sum by eight-byte loads, which can be forwarded from the cut's eight-byte stores. Against `1701c3f`, with the cut at `28ad85a`, the mixed read's deficit was the order's far more than the consumer's: random and wide 1.137 and 1.224 head over base in two sittings, sorted and wide 0.992 and 1.054, random and words 1.044 and 1.084. So the cut's branches on the address's and the length's low bits, taken at random, were most of it: about 41 ns of a 46 ns deficit. The copy's narrow stores under the caller's wide loads were the smaller part, about 26 ns, overlapping the first. Callgrind's model said the same: a mixed read took 458.2 instructions and 7.58 mispredicted branches at the cut, against 403.0 and 2.66 at `1701c3f`, and 1.64 against 0.35 sorted.

**The branch-free cut, refuted.** A cut that took every step and chose a scratch word by a select where its bit was clear, the dummy pointers held by `black_box` so that LLVM kept the selects, took 518.5 instructions and 3.60 mispredictions a mixed read. It read slower in every shape, 1.12 to 1.19x mixed and 1.52x at the suite's shape. Discarded.

**The copy now** (`5098dfce`). On x86-64 both sides copy by `copy_bytewise`, in assembly, as the C library's small copy does. It branches once on the length's class, moves overlapping 4, 8 or 16 bytes from both ends, and past sixty-four loops over 64-byte blocks plus a last block ending at the range's end, every access inside the range. An access in assembly is a sequence of byte-wise atomic accesses, so both sides are the byte-wise atomic copy (RFC 3301's), and no race remains. Every other target keeps the atomic cut. So does the tsan group (`--cfg supdb_tsan`), since the sanitizer sees nothing of an assembly access. A mixed read takes 404.8 instructions and 2.91 mispredictions (0.42 sorted). Mutants, each red: the cut on the private pointer, one side's cut differing, the asm's middle byte, the asm's last block, a plain copy at the lean read. `the_racy_copies_make_the_same_accesses_on_both_sides` holds both sides' access lists equal at every address modulo 8 and every length to 80.

**The pairing at the head** (`f47fe415`'s probe built at `1701c3f` and at the head, the same source and `bench/.cargo/config.toml`). 20 alternated rounds of 3 reps each, at 100,000 keys, pinned to one core (`taskset -c 2`), and a second sitting with the order reversed. The figure is the median of the rounds' head over base:

| phase | shape, order | sitting 1 | sitting 2 |
|---|---|---|---|
| read | mixed, random | 0.896 | 0.827 |
| read | mixed, sorted | 0.971 | 0.975 |
| read | fixed | 1.015 | 0.992 |
| update | mixed, random | 0.981 | 0.995 |
| update | mixed, sorted | 0.980 | 1.018 |
| update | fixed | 1.043 | 1.050 |
| rmw | mixed, random | 0.967 | 0.936 |
| rmw | mixed, sorted | 1.006 | 0.993 |
| rmw | fixed | 1.001 | 1.064 |

The mixed read is at or above `1701c3f`'s in both sittings, and the fixed read is level. The fixed update is 4-5% slower in both, with the rounds' middle half 0.90 to 1.13. The cost count says why (next paragraph), and it is open in `ROADMAP.md`.

**The cost count** (`98ca43bc`). `scripts/cost.sh` has four probes of `shared_copy.rs`, a toggle on one phase function each: `shared_read`, `shared_read_mixed`, `shared_update` and `shared_update_mixed`, 20,000 operations. Separate probes rather than one with two toggles: the script's probe is one toggle over one count, and a function the read and the update share (the pin, the hash, the record's search) is read in each that way. `cost-red.sh`'s step Q is their red input: a load and a branch at the top of `copy_bytewise` read +5.000 an op in `read_shared_records` and in `write_shared`, `cost: RED`. The group's red half (A, G, V, S, B, U, K, T, C, Q) passed at `f47fe415`. Its count died at the head's link on a spent disk, and was run again alone (`sh scripts/cost.sh 1701c3f0 shared_read shared_read_mixed shared_update shared_update_mixed read scan`). Totals, base to head:

| probe | `1701c3f` | head | an op |
|---|---|---|---|
| shared_read | 8,510,209 | 8,490,209 | -1.00 |
| shared_read_mixed | 10,839,762 | 10,843,894 | +0.21 |
| shared_update | 9,170,202 | 9,250,202 | +4.00 |
| shared_update_mixed | 11,361,176 | 11,500,892 | +6.99 |
| read | 96,339,926 | 96,339,926 | 0 |
| scan | 8,236,560 | 8,233,796 | -2.76 |

It reads `cost: RED`, by function: the copy moved from libc's `__memcpy_avx_unaligned_erms` (-22.000 an op in each) into the functions it is inlined into (`read_shared_records` +21.000 and +23.789, `write_shared` +26.000 and +30.568). On the update, line by line from the listings, the copy is 21 an op in the assembly and 3 at its length test, against libc's 22 and about 2 of the call's set-up. The rest of the +4 is outside the copy, on lines this branch changed earlier: `Reader::leave` +1, an atomic access in `atomic.rs` +2, the chain's `LeanChain::One` +1, `non_null.rs` and `mem/mod.rs` +1 each, the hash -1. Which commit put them there is not named.

**What holds it.** tsan runs in CI (`531473de`): a `tsan` job beside the others, on their events, under a 45-minute timeout. The pinned toolchain comes first, then `sh scripts/tsan.sh --install`, which installs the dated nightly the script names (`NIGHTLY=nightly-2026-11-29`, its one definition) with `rust-src`, then `sh scripts/check.sh tsan`. A run without that nightly installs nothing (`RUSTUP_AUTO_INSTALL=0`) and refuses: "tsan: did not run: no nightly-2026-11-29 toolchain (sh scripts/tsan.sh --install)", exit 1. That was shown from an empty `RUSTUP_HOME`, where `--install` then installed `rustc 1.102.0-nightly (6181cc4f0 2026-11-28)`. `tests/source.rs` no longer lists tsan in `CI_NOT_RUN`, and a workflow without the job fails it. `0cba826b` reads `supdb_tsan` as unset in the door's build, and counts the copies' atomic arms there as compiled out; `5098dfce` had left the door's tests red. The in-place test (`04bf77a6`) now takes 31 value lengths from 0 to 511, keys of nine lengths, a reader that reads the key the first writer is putting, and a seal a round. A lean read that skips the recheck fails it in 20 runs of 20, the first tear at lengths from 15 to 256. The test as it was passed that mutant in 3 of 3, and its table froze in some runs and not at all in others.

**The gate at `f47fe415`.** Each group on its own with a `TMPDIR` of its own, 16:16 to 17:12 UTC, 2026-11-29: build, test, stride, onefile, lint, wasm, bench, lists and tsan (lib 39, share 21, shared 15 passed, no data race; the red input 4 races) each `all checks passed`. The fuzz past the gate's ranges passed under `ZFUZZ_CIPHER=1` (236 s) and `ZFUZZ_ONEFILE=1` (160 s). `cross-arm` failed one test of 637, `db::vault::tests::a_length_read_before_any_tag_is_held_to_the_envelope`, with "Cannot allocate memory (os error 12)" at its map of a forged 16 GiB envelope. It fails alike alone, and at `28ad85a` alone, the coordination branch this branch merged, where the crypto pass's `70d3054a` brought it in. Nothing since touches it (`git diff 28ad85a HEAD -- src` is `src/db.rs`'s shared table alone). Every shared-table test passed there, the atomic copies' included.

### The forged envelope under cross-arm (`5a5fa103..b5b3148e`)

What refused the test's map was the kernel's commit, not the emulator's address space. Under `qemu-aarch64 -strace` the ENOMEM is `pager::Back::open`'s whole-file map of the forged envelope, 16 GiB and 64 MiB of tags; the strace prints the length modulo 2^32, 67,376,144. Traced from the host, qemu-user 8.2.2 lays a guest's shared map of a file down as `MAP_SHARED|MAP_ANONYMOUS` over its reservation first, then maps the file over it (`MAP_FIXED`). The anonymous map is charged, and with `overcommit_memory` 0 the kernel refuses one larger than memory and swap. On this container (16,473,316 kB, no swap) a shared anonymous map of `MemTotal`'s bytes is made natively, and one of a page more is refused. With `MAP_NORESERVE`, every size is made. Natively the file is mapped itself, uncharged, at every size to 2^40, and the test fails the same way only where the address space is under the file's length (`prlimit --as` 16 or 12 GiB; at 24 GiB it passes). The hosted runner's cross-arm passed the case; why its emulator could make the map was not read. A `free -b` and `cat /proc/sys/vm/overcommit_memory` in that job's log would say, against the envelope's stored length, 16 GiB and 64 MiB.

The order is kept: the map is the file's length, which the header cannot raise, and a file too large to map is refused at the map, as a real one of its size would be. The test runs the case everywhere (`b5b3148e`). A forged gibibyte, which every host maps, is held to the first chunk's tag. Sixteen are held to a refusal at the tag or, where the host cannot make the map, at the map with ENOMEM, the test printing which it met. Natively it reads the tag; under qemu here and under `prlimit --as` 12 GiB, the map. With the tag check taken out (`Back::over`'s `open_chunk(0, ..)`), the test fails at the gibibyte, natively and under qemu. `1054e7df` had compiled the case out under `supdb_emulated` instead, and is superseded. Gate at `b5b3148e`: cross-arm, build, test, stride, onefile, lint and lists each `all checks passed`, 17:49 to 18:19 UTC.

## Evidence

### ThreadSanitizer

```sh
export CARGO_TARGET_DIR=$(mktemp -d)       # a target of its own
sh release/findings/unsafe/tsan.sh build   # the lib's tests and six integration binaries, std rebuilt under TSan
sh release/findings/unsafe/tsan.sh run lib db::shared_table   # and the other targets below
```

`tsan.sh` runs `cargo +nightly test -Zbuild-std --target x86_64-unknown-linux-gnu --profile checked` with `RUSTFLAGS=-Zsanitizer=thread` and `TSAN_OPTIONS=halt_on_error=0`, two test threads, and writes one log per target to `release/findings/unsafe/out/`. Run 10:04:05 to 10:05:46 UTC:

| target | tests | data races | thread leaks |
|---|---|---|---|
| lib `db::shared_table` | 36 passed | 2 (`rewrite_in_place` at 21036, `lean_overwrite` at 21289, each against a reader's copy) | 0 |
| lib `db::lockfree` | 2 passed | 0 | 0 |
| lib `db::threading` | 2 passed | 0 | 0 |
| lib `db::snap_arena` | 2 passed | 0 | 0 |
| lib `db::pager` | 24 passed | 0 | 0 |
| `share` | 21 passed | 3 (`lean_overwrite` via `Reader::write_shared` against `lean_read` via `read_live_lean`) | 2 |
| `shared` | 14 passed | 3 (the same pair) | 0 |
| `settle` | 33 passed | 0 | 0 |
| `jobs_mapped` | 1 passed | 0 | 2 |
| `jobs_pooled` | 1 passed | 0 | 0 |
| `fuzz concurrent_range` (default seeds) | 1 passed | 0 | 0 |

A target with reports exits 101 with every test passing. That is the sanitizer's exit, not a failure. TSan does not model a standalone `atomic::fence`, so a report on a fence-ordered hand-off would be read before being called a race. Each of the eight above is a plain `memcpy` racing a plain read of the same bytes, which is a race whatever the fences order.

### Miri

```sh
export CARGO_TARGET_DIR=$(mktemp -d)
cargo +nightly miri setup
sh release/findings/unsafe/miri.sh          # every test of the pure modules, one process a test, 10 minutes each
```

`miri.sh` runs each test of the modules with no file mapping and no syscalls beyond the clock (`db::zlz4`, `flatindex`, `block`, `blob`, `bytes`, `index`, `reserve`, `db::radix`, `db::lockfree`, `db::snap_arena`, `db::put_index`, `crypt`: 102 tests). Each runs as `cargo +nightly miri test --lib -- --exact <test>` with `MIRIFLAGS=-Zmiri-disable-isolation`, under the default Stacked Borrows, under a timeout of 600 s, three at a time. It writes `release/findings/unsafe/out/miri-summary.txt`, one line a test. Run 10:06:50 to 11:30:15 UTC. For about its first hour, the module-at-a-time loop this script replaced was still running beside it, so the timeouts below were taken on a machine shared with a second Miri process:

| outcome | tests | what |
|---|---|---|
| pass | 72 | `blob` 3, `block` 7, `bytes` 3, `crypt` 19, `db::lockfree` 1, `db::put_index` 1, `db::radix` 2, `db::snap_arena` 2, `db::zlz4` 8, `flatindex` 14, `index` 1, `reserve` 11 |
| **Undefined Behavior** | 3 | `db::put_index::{a_folding_table_hashes_one_way_at_both_ends, a_table_of_puts_alone_grows_its_index_at_half_load, the_index_population_reaches_every_index_a_table_grows}`: US-0. With `-Zmiri-tree-borrows`, the first is again rejected, at the free (`release/findings/unsafe/out/miri-tb-put_index.log`). |
| test fails under Miri only | 6 | `flatindex::block_tests::{chunk_checksums_round_trip, every_block_round_trips}`, `flatindex::compact_tests::a_compact_record_gives_back_the_extent_it_was_written_from`, and `flatindex::tests::{a_directory_span_is_the_words_the_ranks_read_by, every_key_is_found_with_its_extents, rank_order_matches_key_order}`. Each panics on a `None` from `MappedBlocks::parse` or a lookup: the alignment checks in front of the `BlockRec` and `&[Ext]` casts refuse a `Vec<u8>` that Miri does not place at a 16-byte address, as `malloc` does. The casts are sound. The refusal is a reader behaviour: `hostile-input.md` HL-3 shows it natively (every shape lent at +1..+7 is refused). |
| unsupported by Miri | 5 | `bytes::tests` ×3 (file-backed `mmap`), `crypt::tests::{a_section_lent_once_is_not_walked_again, pages_asked_for_ahead_stay_inside_the_bound}` (`madvise(MADV_POPULATE_WRITE)` at `crypt.rs:736`) |
| timeout (600 s) | 16 | `db::zlz4` ×5 (the damaged-block and part-at-a-time decodes, every effort, the kept tables), `flatindex::{fill_tests::the_sections_length_is_the_composers, tests::damage_never_panics, tests::the_fence_never_changes_where_a_seek_lands}`, `reserve::tests::the_planner_holds_aggregates_rather_than_the_input`, `db::radix` ×2, `db::lockfree::a_retire_list_frees_each_item_once_and_never_early`, `db::put_index::two_keys_that_share_a_tag_are_two_entries`, `crypt::tests::{a_changed_bit_anywhere_is_refused, the_whole_object_decrypts_to_what_was_encrypted, the_writer_writes_whole_megabytes}` |

The eight timeouts in the decoder, `flatindex` and the lock-free list were run again from 11:31 to 12:28 UTC with nothing else running, under a 2,400 s cap, four at a time:

```sh
timeout 2400 cargo +nightly miri test --lib -- --exact <test>
```

The results are in `out/miri-summary-2400s.txt`:
- **pass**, 4: `db::zlz4::tests::{a_damaged_block_never_reads_or_writes_outside_its_buffers_and_agrees_where_both_decode, a_damaged_block_decoded_in_parts_has_the_whole_decodes_verdict_and_bytes, a_block_decoded_a_part_at_a_time_writes_the_whole_decodes_bytes_at_every_stop, the_tables_kept_across_groups_name_no_position_of_an_earlier_group}`. These are the LZ4 decoder's damaged-input tests, which reach every unchecked read and write in `zlz4.rs`, and Miri found no UB in them.
- **timeout**, 4: `db::zlz4::tests::every_case_decodes_to_its_input_under_every_effort`, `flatindex::fill_tests::the_sections_length_is_the_composers`, `flatindex::tests::damage_never_panics`, `db::lockfree::a_retire_list_frees_each_item_once_and_never_early`. These are too large for Miri at this cap. A Miri run of them needs their case counts cut under `cfg(miri)`.

The other eight 600 s timeouts (`reserve`, `db::radix`, `db::put_index::two_keys_that_share_a_tag_are_two_entries`, three `crypt`, `flatindex::tests::the_fence_never_changes_where_a_seek_lands`) were not rerun.

The script writes `release/findings/unsafe/out/miri-summary.txt`. This run's copy is `miri-summary-600s.txt`, and each test's log is under `out/miri/`.

Under Miri, `flat_isa()` reports the baseline, so the AVX loops (US-2) are not exercised. The `db.rs` memtable code (US-1, US-3, US-4) cannot run under Miri, because it allocates through `blocks::alloc`'s anonymous mappings.
