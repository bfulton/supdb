# Supdb

[![main](https://github.com/bfulton/supdb/actions/workflows/main.yml/badge.svg?branch=main)](https://github.com/bfulton/supdb/actions/workflows/main.yml)

Supdb is an embedded key-value storage engine for Rust: a log-structured merge-tree read through `mmap`, with any number of reader threads beside one writer, snapshots, atomic batches, and a commit that is durable when it returns, [by default](docs/rust.md#durability-and-isolation). A key holds one value or an ordered list of them. The engine picks its data layouts at run time, from what it measures. It is for a program in which one thread writes, others read and scan much more, and the store is up to about the size of memory.

<!-- printed: what it is worth -->

In memory, on average over 10K to 3M keys and 1 to 3 threads, it answers point reads at 2.2x LMDB's rate, 8.7x RocksDB's and 1.2x FASTER's (1.0x from 1M keys), and scans at 1.7x LMDB's and 16x RocksDB's. FASTER, which has no scans, is over 5% ahead of it on average in 5 of the 10 workloads [compared](#results). Once a store of [numbered keys](bench/README.md#what-the-readme-counts) is about as large as its memory limit, the layout it picks reads at 15x the rate of the one it started with, and scans at 17x. It pays in stored bytes, in [bytes written](docs/design.md#amplification) under random writes, in reopen time and in reads beside a writer.

<!-- /printed -->

## Usage

```toml
[dependencies]
supdb = { git = "https://github.com/bfulton/supdb" }
```

```rust
use supdb::{Db, Options};

let mut db = Db::create(std::path::Path::new("./store"), Options::default())?;

db.put(b"config", b"v2");                  // one value for a key
db.append(b"user:42", b"logged in");       // or many
db.append(b"user:42", b"opened report");
db.commit()?;                              // durable when this returns

db.read_all(b"user:42", |value| println!("{}", String::from_utf8_lossy(value)))?;
db.scan_prefix(b"user:", 100, |key, value| {
    println!("{} {}", String::from_utf8_lossy(key), String::from_utf8_lossy(value))
})?;
db.close()?;
```

`Db::create` makes a new store and refuses a directory that holds one, which `Db::open` opens.

The [usage guide](docs/rust.md) covers transactions, reader threads, snapshots, checkpoints, errors, and the [durability and isolation](docs/rust.md#durability-and-isolation) a store can be opened with: a commit durable at once, every `n`th, or at a `sync`; and writes seen by the batch, or each by itself from any thread. A store can be [encrypted](docs/encryption.md).

## Status

Supdb is before 1.0, and is taken as a git dependency: it is not on crates.io. Coding agents write the code, under the orders in [`CLAUDE.md`](CLAUDE.md).

- **Interface:** it may change before 1.0, and the [changelog](CHANGELOG.md) lists each change a caller meets.
- **Stores:** a release opens every store from `STORE_FORMAT_OLDEST` to its own format, today those 0.1.0 wrote among them. It brings an older one to its own format at the open, and an older release then refuses it.
- **Targets:** 64-bit little-endian Unix; CI covers Linux on x86-64 and ARM, and macOS. Choosing a layout at run time and encrypting a live store need Linux. The reader alone also runs in a browser. C, Python, and JavaScript bindings are on the [roadmap](ROADMAP.md).

## When not to use it

Look elsewhere, or read [the design](docs/design.md) first:

- For random writes into a store well past 10 GiB: every new byte is [written again](docs/design.md#amplification) as the store grows, more often the larger it is.
- For several processes: [one has a store open](docs/rust.md#one-open-at-a-time) at a time.
- For many threads writing batches: a store has [one writer](docs/design.md#the-data-model-and-the-api). Threads [write beside each other](docs/rust.md#writers-on-other-threads) only where each write is seen by itself and none is durable until a `sync`.
- Where a restart must be quick: an open reads [every key section](docs/design.md#the-segment).
- Where [disk space](docs/design.md#amplification) matters more than reads.
- Where a store is several times the size of memory: point reads there are [about as fast as LMDB's](docs/measurements.md#beside-lmdb-and-rocksdb-at-four-times-the-bound), and a tenth slower on one thread.
- For point reads and updates with no scans, in a store well within its memory, where nothing need survive a crash of the program until a checkpoint: from about a million keys FASTER [is faster](#results) in most mixes of the two and beside a steady writer, and level in reads alone.
- In a container with less memory than the records take, for a writer at full speed beside scans: at four fifths of what they take [a few of the runs measured were killed](docs/measurements.md#a-store-loaded-beside-scans-in-a-container).
- Where a media error must not end the process: files are [read through mappings](docs/design.md#reading-through-a-mapping), and one arrives as `SIGBUS`.

## Results

![Supdb, LMDB and RocksDB from ten thousand to a million keys: loads, point reads, scans, three mixes of reads and updates and the open after a crash](docs/figures/full/latest/full-overview.svg)

<!-- printed: its rate over each competitor's -->

FASTER, which syncs no commit, is not drawn. Supdb's rate over the competitor's, so that under 1x is behind:

| In memory, 10K to 3M keys | LMDB | RocksDB | FASTER |
|---|---|---|---|
| Point reads | 2.2x (1.5 to 3.6) | 8.7x (4.8 to 22) | 1.2x (0.92 to 1.6) |
| Scans of 100 entries | 1.7x (1.3 to 2.1) | 16x (8.8 to 24) | no scans |
| Ordered load | 1.0x (0.82 to 1.3) | 1.3x (1.1 to 1.5) | 2.2x (1.4 to 4.4) |
| Shuffled load | 6.3x (1.4 to 18) | 1.2x (0.90 to 1.6) | 1.3x (0.75 to 2.5) |
| Mix A, half updates | 8.4x (4.6 to 18) | 2.9x (2.2 to 4.5) | 0.91x (0.65 to 1.1) |
| Mix B, 5% updates | 3.6x (2.9 to 5.2) | 6.1x (5.2 to 6.9) | 0.96x (0.77 to 1.1) |
| Mix C, all reads | 2.0x (1.4 to 2.4) | 9.2x (7.2 to 12) | 1.0x (0.82 to 1.2) |
| Mix D, reads of the latest | 1.7x (1.4 to 1.8) | 5.2x (4.3 to 5.9) | 0.82x (0.74 to 0.87) |
| Mix E, scans of 50 | 1.6x (1.1 to 1.9) | 14x (8.1 to 24) | no scans |
| Mix F, read-modify-write | 7.9x (4.8 to 13) | 3.8x (3.0 to 5.0) | 0.74x (0.59 to 0.86) |
| Reads beside a writer | 1.5x (0.87 to 2.1) | 10x (6.6 to 14) | 0.53x (0.44 to 0.66) |
| Updates beside a reader | 4.9x (2.8 to 11) | 0.62x (0.39 to 1.0) | 0.89x (0.54 to 1.2) |
| Open after a crash | 0.025x (0.003 to 0.20) | 0.47x (0.11 to 2.9) | not run |

| 3M keys, 0.26 and 0.32 of the memory limit | LMDB | RocksDB | RocksDB with LZ4 | FASTER |
|---|---|---|---|---|
| Point reads | 2.1x (1.8 to 2.4) | 8.2x (7.7 to 9.3) | 9.0x (8.3 to 10) | 1.0x (0.85 to 1.1) |
| Scans of 100 entries | 1.6x (1.4 to 1.8) | 11x (10 to 12) | 11x (11 to 12) | no scans |
| Ordered load | 1.3x (1.3 to 1.4) | 1.5x (1.5 to 1.5) | 1.5x (1.5 to 1.5) | 2.0x (2.0 to 2.0) |
| Shuffled load | 16x (16 to 16) | 1.5x (1.5 to 1.5) | 1.6x (1.5 to 1.6) | 0.47x (0.45 to 0.50) |
| Mix A, half updates | 14x (13 to 16) | 3.8x (3.6 to 4.0) | 3.4x (3.2 to 3.6) | 0.70x (0.62 to 0.79) |
| Mix B, 5% updates | 4.2x (3.9 to 4.5) | 6.6x (6.4 to 6.8) | 6.5x (5.7 to 7.3) | 0.73x (0.71 to 0.76) |
| Mix C, all reads | 2.1x (2.1 to 2.1) | 9.2x (8.6 to 9.8) | 9.3x (8.6 to 10) | 0.84x (0.79 to 0.89) |
| Mix D, reads of the latest | 1.2x (0.86 to 1.7) | 4.5x (2.8 to 7.1) | 4.3x (2.7 to 6.7) | 0.81x (0.75 to 0.87) |
| Mix E, scans of 50 | 1.3x (1.1 to 1.4) | 8.9x (7.6 to 10) | 8.7x (7.1 to 11) | no scans |
| Mix F, read-modify-write | 12x (12 to 13) | 4.6x (4.3 to 5.0) | 4.3x (4.1 to 4.5) | 0.67x (0.66 to 0.68) |
| Reads beside a writer | 0.062x (0.017 to 0.23) | 0.97x (0.34 to 2.8) | 0.72x (0.19 to 2.8) | 0.42x (0.23 to 0.78) |
| Updates beside a reader | 9.5x (9.3 to 9.7) | 0.75x (0.74 to 0.76) | 0.74x (0.69 to 0.79) | 0.74x (0.72 to 0.76) |
| Open after a crash | not run | not run | not run | not run |

| 10M keys, 0.86 and 1.08 of the memory limit | LMDB | RocksDB | RocksDB with LZ4 | FASTER |
|---|---|---|---|---|
| Point reads | 4.5x (1.2 to 17) | 37x (8.7 to 102) | 22x (3.7 to 77) | 26x (6.1 to 71) |
| Scans of 100 entries | 3.7x (1.2 to 9.9) | 40x (28 to 63) | 32x (23 to 49) | no scans |
| Ordered load | 1.2x (1.1 to 1.2) | 1.3x (1.1 to 1.4) | 1.2x (1.1 to 1.3) | 2.0x (1.9 to 2.1) |
| Shuffled load | 16x (14 to 18) | 1.3x (1.2 to 1.4) | 1.2x (1.1 to 1.3) | 0.40x (0.39 to 0.41) |
| Mix A, half updates | 11x (10 to 11) | 10x (10 to 10) | 9.1x (8.7 to 9.5) | 11x (9.3 to 12) |
| Mix B, 5% updates | 4.7x (4.4 to 5.0) | 25x (16 to 38) | 23x (14 to 36) | 21x (14 to 32) |
| Mix C, all reads | 3.4x (2.2 to 5.2) | 34x (18 to 63) | 31x (17 to 55) | 29x (18 to 47) |
| Mix D, reads of the latest | 2.2x (1.6 to 2.9) | 15x (12 to 20) | 13x (10 to 18) | 3.5x (2.3 to 5.3) |
| Mix E, scans of 50 | 1.7x (0.92 to 3.0) | 19x (14 to 25) | 16x (13 to 21) | no scans |
| Mix F, read-modify-write | 8.2x (7.7 to 8.7) | 14x (14 to 15) | 12x (12 to 13) | 13x (11 to 16) |
| Reads beside a writer | 1.6x (1.2 to 2.2) | 2.6x (1.7 to 4.0) | 2.6x (1.7 to 4.0) | 1.2x (0.80 to 1.8) |
| Updates beside a reader | 41x (35 to 48) | 2.1x (2.0 to 2.2) | 2.2x (2.1 to 2.2) | 0.62x (0.57 to 0.67) |
| Open after a crash | not run | not run | not run | not run |

Each is the geometric mean over sizes, limits and threads, with the range after it, an open's rate being one over its time. Commits are synced, but beside FASTER, where nothing is durable until a checkpoint of its or a `sync` of Supdb's. Mixes draw their keys as [YCSB](https://github.com/brianfrankcooper/YCSB) does and commit 100 updates at a time, where YCSB commits each. In memory RocksDB's loads end with a flush the suite no longer asks it for, and it loads and reads small stores faster without ([how much](bench/EVIDENCE.md#rocksdbs-settings-paired)). Under a limit it loads faster than here as the suite now opens it ([how much](bench/EVIDENCE.md#recycled-logs-under-a-memory-limit)).

<!-- /printed -->

<!-- printed: its rate over random ids -->

Over random ids, in rows of the same commits near the memory limit, its factors in point reads, scans and mixes C and E were 0.51x those over numbered keys on average, 0.35 to 0.69 ([each](bench/README.md#what-the-readme-counts)).

<!-- /printed -->

<!-- printed: the table of cells -->

| Competitor | A commit survives | Won | Mixed win | Level | Mixed loss | Lost | Median win | Median loss |
|---|---|---|---|---|---|---|---|---|
| [RocksDB](https://github.com/facebook/rocksdb) | a power cut | 626 | 39 | 138 | 21 | 97 | 9.7x | 3.6x |
| [RocksDB](https://github.com/facebook/rocksdb) | its process's death | 245 | 7 | 3 | 11 | 49 | 9.3x | 2.7x |
| [LMDB](https://github.com/LMDB/lmdb) | a power cut | 403 | 35 | 85 | 20 | 75 | 2.6x | 5.3x |
| [LMDB](https://github.com/LMDB/lmdb) | its process's death | 216 | 26 | 9 | 10 | 53 | 2.2x | 3.5x |
| [FASTER](https://github.com/microsoft/FASTER) | nothing until a checkpoint | 145 | 55 | 82 | 40 | 124 | 1.9x | 2.0x |

Against FASTER nothing of Supdb's is durable until a `sync`. Of those 446 cells 250 are of a store that builds no log frames, by an option its documentation hides; and 72 are of threads that write through handles of their own, a mode the crate marks as an experiment. FASTER's checkpoint, the one its release takes, is part of what was measured: 50 of the cells are loads that wait for it or updates that follow it, each key's first copying its record, and a FASTER that takes none is faster in most of those it was paired in ([by how much](bench/ARMS.md#faster)).

Under a memory limit 304 of RocksDB's cells are against it uncompressed, where Supdb wins 198; of its 304 against RocksDB with LZ4 it wins 182.

<!-- /printed -->

<!-- printed: what a cell rests on -->

A cell is one measure of one workload at one size against one competitor. It is won when Supdb is more than 5% ahead on average and more than 5% behind in no round. The 2,614 cells are 1,164 different measurements, counted again for each durability, configuration of the competitor and memory limit. Each is over 3 to 7 rounds, on virtual machines of 4 CPUs and 16 GB of memory, and rests on those rounds: the cells of one round move together. Keys are sixteen digits, numbered with no gap, and values are 100 bytes, 50% of them compressible, so that the stores in memory hold 1.2 to 348 MB of records, beside a cache the processor's cores share of 273 and 528 MB. A pass makes its count of operations and goes on until it has lasted 0.1 s, but for a burst of updates and a cold read, which end at their count, and an open and the first read after it, which are one event. Of the 1,846 rates and latencies with a pass's time recorded, half rest on a pass of Supdb's of 0.12 s or less, and the longest, in the shuffled load of 10M keys, takes 24 s. The rows are of 19 December 2026, at commits `31ad7f1` and `4c44eb6`. [How the rows were run and are read](bench/README.md#what-the-readme-counts) is a page of its own.

<!-- /printed -->

<!-- printed: what it loses -->

These are the kinds of cell it loses more than half of, and the rates and latencies it is behind in by over 10x in any cell, with how far at most ([how many of each](bench/README.md#what-supdb-loses)):

- To RocksDB, 146 of 1,236 cells: after a crash, open time from a cold cache (52x) and open time; while one thread reads and another updates, p99 commit latency, p99.9 commit latency (13x), p99 read latency (14x) and p99.9 read latency (30x); in the ordered load, stored bytes; under a held snapshot, growth of its files.
- To LMDB, 128 of 932 cells: after a crash, open time (318x) and open time from a cold cache (297x); in the ordered load, stored bytes and bytes written; under a held snapshot, growth of its files; while one thread reads and another updates, p99 read latency (412x), p99.9 read latency (157x) and read rate (59x).
- To FASTER, 124 of 446 cells: while one thread reads and another updates, p99 commit latency, p99 read latency, p99.9 read latency (37x), read rate, median read latency, p99.9 commit latency (63x) and bytes read; in the shuffled load, p99 commit latency and bytes read; in mix F, rate; in mix F with adjacent hot keys, rate.

RocksDB's stored bytes hold the 4 MiB it allocates for its manifest and gives back when it closes. Without them it would be ahead in 6 more cells.

The ordered load is the only one whose bytes written these rows count. For the shuffled load and random updates, [pairings beside RocksDB](docs/measurements.md#bytes-the-device-writes-beside-rocksdb) do.

In no count is the memory a held snapshot makes it keep: up to 2.4 bytes for each byte stored, where a competitor kept at most 0.007.

<!-- /printed -->

<!-- printed: the caches beside each other -->

Supdb reads through the kernel's page cache, as LMDB does. Its [block cache](docs/glossary.md) holds merged results of scans and no disk blocks, starts at an eighth of the machine's memory, about 2 GB here and more than any of the stores in memory, and grows into what the store's files leave free. RocksDB reads through its block cache, 256 MB in the rows in memory, and has write buffers of 0.5 to 32 MB, sized to the store.

<!-- /printed -->

Every engine is [compiled](bench/ARMS.md) for one level of the processor, and [all but one](bench/ARMS.md#one-build) with link-time optimization, which a program that builds Supdb [sets for itself](docs/rust.md#building).

<!-- rows: bench/runs/full/20261219T134122Z-4c44eb6.json bench/runs/full/20261219T180759Z-4c44eb6.json bench/runs/ooc/20261219T114529Z-31ad7f1.json bench/runs/ooc/20261219T163730Z-31ad7f1.json -->

<!-- ids: bench/runs/full/20261202T013032Z-5488cd3.json bench/runs/ooc/20261202T072813Z-5488cd3.json bench/runs/ooc/20261202T110956Z-5488cd3.json bench/runs/full/20261204T032744Z-acf1c2a.json -->

<!-- numbered: bench/runs/full/20261201T200633Z-5488cd3.json bench/runs/ooc/20261201T124253Z-5488cd3.json bench/runs/ooc/20261201T154958Z-5488cd3.json bench/runs/full/20261204T025838Z-acf1c2a.json -->

<!-- band: bench/runs/quick/20261203T023728Z-d01d0aa.json bench/runs/quick/20261203T024128Z-d01d0aa.json bench/runs/quick/20261203T024239Z-d01d0aa.json bench/runs/quick/20261203T060428Z-8047cc6.json bench/runs/quick/20261203T060628Z-8047cc6.json bench/runs/quick/20261203T061025Z-8047cc6.json bench/runs/quick/20261203T204732Z-33eb928.json bench/runs/quick/20261203T205209Z-33eb928.json bench/runs/quick/20261204T034503Z-a7408a6.json bench/runs/quick/20261204T034539Z-a7408a6.json bench/runs/quick/20261204T034708Z-a7408a6.json bench/runs/quick/20261204T061057Z-bcdbe9b.json bench/runs/quick/20261204T061236Z-bcdbe9b.json bench/runs/quick/20261204T061430Z-bcdbe9b.json bench/runs/quick/20261204T185736Z-f22b2fc.json bench/runs/quick/20261204T190212Z-f22b2fc.json bench/runs/quick/20261204T190351Z-f22b2fc.json bench/runs/quick/20261205T004709Z-b279090.json bench/runs/quick/20261205T004839Z-b279090.json bench/runs/quick/20261205T005023Z-b279090.json bench/runs/quick/20261217T155603Z-51cbf0b.json bench/runs/quick/20261217T160406Z-51cbf0b.json bench/runs/quick/20261217T163028Z-51cbf0b.json -->

## How it chooses a layout

Each layout and path below ships in some engine, where the application picks it. Supdb picks among them itself, at run time, from what it measures, for keys whose values take at most 256 bytes together. A partition that holds one key with more keeps the first layout, and a longer value goes through the log. `Options::inline_bytes` raises that limit, and no row measures it raised.

- **Read layout:** a hash index over uncompressed records, which is how every store starts. Once the store does not fit in memory, a second copy of the same records may stand in for them: records compressed into pages, or a plain array of values where the keys are consecutive numbers and the values one length. It switches to the second once the page faults the copy would have saved have cost more time than making it takes, and goes back when the copy stops paying ([the rule](docs/design.md#how-a-form-is-chosen)). RocksDB ships the first two as its PlainTable and block-based formats, and [Berkeley DB](https://docs.oracle.com/database/bdb181/html/gsg/JAVA/accessmethods.html) the third as Queue, its method for records of a fixed length.
- **Write path:** through the write-ahead log, or appended straight to a data file. The second is taken in a store in the clear for keys that arrive above the greatest key, and begins only while the live table is empty and nothing is staged. In RocksDB an application gets it by writing sorted files with `SstFileWriter` and [ingesting them](https://github.com/facebook/rocksdb/blob/main/include/rocksdb/sst_file_writer.h).

<!-- printed: what a choice is worth -->

What a choice is worth is Supdb's rate over its own with the choice taken away, the geometric mean over sizes, limits and threads, with the range after it:

| Taken away | Rate | In memory, 10K to 3M keys | 3M keys, 0.26 and 0.32 of the memory limit | 10M keys, 0.86 and 1.08 of the memory limit |
|---|---|---|---|---|
| The second layout | Point reads | 0.99x (0.89 to 1.08) | 1.00x (0.95 to 1.10) | 15x (7.75 to 26) |
|  | Scans of 100 entries | 0.97x (0.83 to 1.15) | 0.97x (0.94 to 1.05) | 17x (10 to 33) |
|  | Mixes A to F | 1.03x (0.85 to 1.22) | 1.00x (0.60 to 1.30) | 8.12x (3.15 to 15) |
|  | Reads beside a writer | 0.96x (0.85 to 1.05) | 0.24x (0.13 to 0.45) | 3.59x (2.44 to 5.29) |
|  | Updates beside a reader | 0.98x (0.88 to 1.09) | 2.10x (1.90 to 2.32) | 2.99x (2.71 to 3.30) |
|  | Ordered load | 0.97x (0.86 to 1.08) | 1.11x (1.08 to 1.14) | 0.87x (0.86 to 0.87) |
|  | Shuffled load | 0.97x (0.88 to 1.10) | 0.98x (0.94 to 1.03) | 0.87x (0.77 to 0.97) |
| The cache of merged scans | Scans after a burst of updates | 2.24x (0.84 to 17) | 2.97x (0.88 to 15) | 0.98x (0.78 to 1.11) |
|  | Updates in the burst | 0.73x (0.48 to 1.08) | 0.50x (0.36 to 0.83) | 0.98x (0.73 to 1.20) |
|  | Mixes A to F | 1.17x (0.76 to 5.29) | 0.99x (0.48 to 2.59) | 1.03x (0.76 to 1.49) |
|  | Reads beside a writer | 1.03x (0.94 to 1.11) | 0.041x (0.012 to 0.14) | 1.01x (0.89 to 1.16) |
|  | Updates beside a reader | 0.40x (0.20 to 0.90) | 0.39x (0.38 to 0.39) | 0.98x (0.95 to 1.01) |

The mixes are those that draw their keys as YCSB does. In memory no second layout is built, and a store given one there reads slower ([measured](docs/measurements.md#the-hot-partitions-served-raw)). The table below is the time the default takes over that of the best of the arms that hold a layout or the cache fixed, picked for each cell on the other rounds than the one compared. No arm holds the second layout from the start ([open](ROADMAP.md#evidence)).

| | Cells | Median | 90th percentile |
|---|---|---|---|
| In memory, 10K to 3M keys | 345 | 1.04x | 1.32x |
| 3M keys, 0.26 and 0.32 of the memory limit | 84 | 1.03x | 6.73x |
| 10M keys, 0.86 and 1.08 of the memory limit | 84 | 1.04x | 1.35x |

<!-- /printed -->

## How a change is accepted

<!-- printed: the first version's share -->

On the suite of 19 December 2026 at 10K to 300K keys, [the first version](bench/ARMS.md#the-first-version) can run 492 of the 1,002 cells. Of those 492, it wins 16% and the engine of that day 70%.

<!-- /printed -->

<!-- first-version: bench/runs/first-version/quick/20261219T145815Z-f0e2f38.json -->

Every change goes through [one loop](CONTRIBUTING.md#how-a-change-lands), which runs the engine against the engine before it. A change has to improve the cells it is for, and one that [the check](bench/DESIGN.md#the-duet) reads slower is refused unless it declares the loss and what it buys. What the check cannot time, readers beside a writer among it, is read from later rows. The losses chosen so far, and what each buys, are [listed](bench/DESIGN.md#acceptable-losses).

## How it is tested

- **Crashes:** a writer is [killed](tests/kill.rs) mid-commit, and [power is cut](tests/power.rs) at every step of a store's history, with whatever no sync covered lost or torn. Every commit its sync policy had made durable must be there after, and none in part.
- **Answers:** a [differential fuzz](tests/fuzz.rs) drives random operations over random configurations against a model.
- **Damage:** a segment [altered with its checksums recomputed](tests/forged.rs) must make no segment reader panic or hang. Each file of [a set built to mislead](tests/hostile.rs) must be read right or refused by each of them. A checksum finds damage, not a hand that makes it anew: records altered on purpose [can be read without an error](docs/layout.md#66-records), but for a store under [a cipher you supply](docs/encryption.md#what-a-change-to-the-directory-does).
- **Concurrency:** the [thread](scripts/tsan.sh) and [address](scripts/asan.sh) sanitizers run over most of the tests, the [loom](src/db/loom_models.rs) model checker over the pins, the publish, the retire lists, a shared table's locks and a close, and the whole suite on ARM, whose memory order is weaker.
- **Unsafe code:** reading through `mmap` and sharing memory between threads without locks take a lot of it. The address sanitizer sees the heap and not what is mapped, and [Miri](scripts/miri.sh) checks the key index, the block decoder and a segment's reads.
- **Format:** a [second reader](scripts/layout.py) in Python, written from the [layout document](docs/layout.md) alone, reads checked-in stores in the clear, some of them 0.1.0's, and must find in each the keys and values that were written.

## Prior work

**Engines tuned to a workload.** The [RUM conjecture](https://openproceedings.org/2016/conf/edbt/paper-12.pdf) says an access method cannot minimize read, update, and memory overheads together. [Design Continuums](https://www.cidrdb.org/cidr2019/papers/p143-idreos-cidr19.pdf) put many key-value designs in one parameterized space, search it for the design a stated workload wants, and envision stores that move through it as the workload changes. [Cosine](https://www.vldb.org/pvldb/vol15/p112-chatterjee.pdf) searches such a space for a workload, a cloud budget and a performance target. [RusKey](https://arxiv.org/abs/2308.07013) and [ArceKV](https://www.vldb.org/pvldb/vol19/p958-liu.pdf) change the shape of an LSM-tree while it runs. [Jitskit](https://arxiv.org/abs/2605.24096) has coding agents write one new store for each workload, from a stated spec.

**Engines with several layouts.** [Fractured mirrors](https://www.vldb.org/conf/2002/S12P03.pdf), [Oracle Database In-Memory](https://docs.oracle.com/en/database/oracle/oracle-database/21/inmem/intro-to-in-memory-column-store.html), and [Vertica's projections](https://www.vldb.org/pvldb/vol5/p1790_andrewlamb_vldb2012.pdf) keep one table in several layouts, and the optimizer picks one per query. [OctopusDB](https://www.cidrdb.org/cidr2011/Papers/CIDR11_Paper25.pdf) proposed a log with the views of it that the workload calls for, [Evolutionary Data Systems](https://arxiv.org/abs/1706.05714) an engine that moves between a key-value store and a column store as its workload does, and [H2O](https://dl.acm.org/doi/10.1145/2588555.2610502) is an adaptive store that decides its layouts from the queries it sees. [SILT](https://www.sigops.org/s/conferences/sosp/2011/current/2011-Cascais/01-lim-online.pdf) keeps one key-value store in three formats and moves entries between them as they age, and [Real-Time LSM-Trees](https://arxiv.org/abs/2101.06801) give each level of an LSM-tree a layout from rows to columns. [InnoDB](https://docs.oracle.com/cd/E17952_01/mysql-8.0-en/innodb-adaptive-hash.html) watches the searches of its B-trees and builds a hash index over the pages they favor, by itself. Berkeley DB and RocksDB ship several layouts, and the application picks one per database or column family.

**What is different here.** Supdb is one LSM store that chooses among its three read layouts online. Its records stay where they are, and the other two layouts are copies of them that it builds and drops. Nothing migrates between designs, and the price is the one the conjecture names: space and updates.

## Documentation

- **To use it:** [usage](docs/rust.md), [encryption](docs/encryption.md), [security](SECURITY.md), [changes by release](CHANGELOG.md), and the [browser reader](web/README.md), which reads a published file over HTTP or [S3](https://docs.aws.amazon.com/AmazonS3/latest/userguide/Welcome.html).
- **To judge it:** the [design](docs/design.md) and the [measurements](docs/measurements.md) behind it, [how the suite measures](bench/DESIGN.md), [each engine's settings](bench/ARMS.md), [what the method rests on](bench/EVIDENCE.md), and the [file format](docs/layout.md).
- **To work on it:** [contributing](CONTRIBUTING.md), [running the suite](bench/README.md), the [roadmap](ROADMAP.md), and the [glossary](docs/glossary.md).

## Developing

```sh
cargo supdev setup         # install what the checks need
cargo supdev check dev     # the unit tests, then the engine timed against main
```

[`CONTRIBUTING.md`](CONTRIBUTING.md) says how a change lands. Two sections of [`CLAUDE.md`](CLAUDE.md) say what one must not break: *Invariants a change must not break* and *Rules the bugs left*.

## License

MIT. See [`LICENSE`](LICENSE), and [`THIRD-PARTY.md`](THIRD-PARTY.md) for what it links and carries.
