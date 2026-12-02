DRAFT 2, after an independent read against the tree at `bb1a7397`. Two things are still owed before it is handed over: the cost section, from the final count against `b3a043dc`, and a last read of every line at the final commit.

Title: The audits' fixes, a log laid in pages, sealed files version 2, thirteen roadmap items, and the pricing arms out of `Options`

What a store does differently, what its files hold differently, what was fixed, and what it costs by the count. Open work is in `ROADMAP.md`.

## What a store does differently

- A key over 65,535 bytes and a value past the bound a log record can hold are refused at every write entry point (`MAX_KEY_LEN`, `MAX_VALUE_LEN`), where a release build stored the key as another key and cut the log at the value.
- A segment, an envelope or a log that was changed is refused, not answered from: a key section whose checksum word was zeroed, a length that sizes an allocation before it is checked, a superblock offset at the top of its range, a log frame of a kind this release does not read, a header word past 32 bits in the browser.
- Damage to a commit a sync had covered is refused at the open, where it read as a torn tail and the open dropped that commit and every one after it. The last synced commit alone still reads as a tear.
- The failure a store keeps is answered to a conditional write too, and a directory sync that fails beside a seal in flight is that seal's failure. Under `SyncPolicy::Explicit` a batch whose spill or write failed is not written later by a drop.
- A scan's limit counts the keys that hold a value, in `Reader::scan`, `Blob::scan`, `scan_counts` and the wasm scans. `Reader::scan_page` answers a page and where the next one starts.
- A conditional write, `put_if` and `delete_if`, on the writer and a transaction, and on a handle of a shared table (`CondWrite`; `Options::shared_writers` is an experiment). `Reader::rmw` is atomic on every path.
- `Options::verify_at_open` skips the open's check of each segment's key section; a merge verifies its inputs whatever it says.
- A merge starts only over inputs a manifest slot on the device names.
- Under a cipher: an envelope opens only as the object and the kind it was sealed as (`crypt::encrypt_for`, `decrypt_for`, `open_for`, and `{ context }` in the browser); a retired log file put back from another history is refused; keys are wiped at drop.
- `Options` has 180 public fields where it had 423. The options that priced a shape the measurements have since settled are gone, with their suite arms; the experiments kept and the tests' seams are hidden from the docs, and every public option has a doc.
- The wasm host ABI passes an object's length as `f64` (`supdb_host_len`, `supdb_open_plan`), so an object of 4 GiB or more is refused at open where its length arrived modulo 2^32.

## What its files hold differently

- A log file is laid in 4096-byte pages, each with a 16-byte header that names the sequence below which every commit was synced; the first page's lies past the file's own header. The log's kind byte carries a bit for it; a file of the kind before is read and appended in its own layout until its next rotation. `STORE_FORMAT` does not move: a reader from before refuses the kind it does not know.
- Sealed files are envelope version 2 and the store's marker is version 2: a build from before refuses the store, and this build refuses a version 1 store by name. A sealed log's header carries its id and its wrapped key. `tests/data/crypt-v2.bin` holds the layout for the writer and the browser's reader.
- A manifest slot carries a word that says no partition it names holds a record with no value; a reader from before stops at the word before it. A merge's output says that it is one, with the sequence it covers, on its superblock's page.
- A segment's superblock has a flags word: a segment written without block checksums says so, and a flag this release does not know is refused. A key whose values pass 4 GiB in one segment is cut into several extents.

## Fixed

Where a test can hold a fix, the commit that made it names one that was red before.

- Wrong answers and lost data: ten, among them the long key, the wrapped value length, checksums switched off for every store in the process by one writer, a held batch written after its failed spill.
- Panics, a dead wasm instance and undefined behaviour: eleven, among them the memtable's index freed under a live reference (Miri), a data race in the shared table's copy (ThreadSanitizer), AVX code run on the caller's word.
- Encryption, among them: nonces repeated between envelopes whose ids share eight bytes, an envelope that opened as another object, an unauthenticated kind byte in a sealed log's header.
- Supply chain and workflows: workflow permissions start from read and are widened by job (`pr-caches.yml`, whose one job deletes caches, starts from that); every action pinned to a commit; dispatch inputs held to digits; `publish = false`; `lz4_flex` 0.11.7, and the floors of `memmap2` and `libc` raised to what is tested; `bank-row.yml`'s push in a job that builds nothing.
- Flaky tests, each to a cause: where the premise or the wait was the test's, fixed in the test; eight defects of the engine; one in the tests' own holds.
- Under `Options::shared_writers`, a freeze waited on a snapshot held by a handle that had written.

## The suite

- Every arm's mixes begin on a store read through by the arm's own reads, and the row carries a cold point read (`read-cold`) where the machine's last-level cache can be read, each round after every core's caches are walked over, held to reading slower than the rounds beside it.
- The load's device bytes are read at the store's device, on macOS too.
- A cut rep's kills stay the row's, and the gate fails a row on any kill.
- `threads-RMW`'s one-writer arms go through `put_if`.
- The first row after the read-through, the cold read, the device bytes and the `put_if` arms is a definition step, banked on its controls.

## Checks

- rustdoc with warnings denied in `lint`; ThreadSanitizer over the shared table's tests as a job of `ci`; `unsafe_op_in_unsafe_fn` denied.
- The cost count builds both sides at one path, so one tree builds to one layout.

## What it costs by the count

By `sh scripts/cost.sh b3a043dc`, instructions an operation, against main:

- Every probe counts fewer than main but the shared table's point reads: about 4 fewer on a durable load, 5 on a commit, 74 on a point read, 360 on a scan, 40 on the mixed round, 50 on the merge probe.
- The shared table's point read (`Options::shared_writers`): 24 more at hundred-byte values and 34 at mixed lengths, for a copy under the record's lock that is no data race. The update is level.
- Inside the totals: the length checks are about 3 an operation of a batch and 2 of a single write; the scans' limit and paging about 14 an operation of the mixed round.
- The log's pages, by callgrind over a commit probe and over the open: a synced commit of one 128-byte record about 680 instructions against 430, one of sixteen about 1,580 against 1,610; a replayed record about 30.

`bench/DESIGN.md` states each as a price paid and what it buys; the shared read is a roadmap item.

STILL TO DO at the last read: every line again at the final commit; "ten" and "eleven" by bullet; the title's "thirteen" against #49's message.
