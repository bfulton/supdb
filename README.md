# Supdb

[![main](https://github.com/bfulton/supdb/actions/workflows/main.yml/badge.svg?branch=main)](https://github.com/bfulton/supdb/actions/workflows/main.yml)

Supdb is an embedded key-value storage engine for Rust: a log-structured merge-tree read through `mmap`, with one writer, any number of reader threads, snapshots, atomic batches, and a commit that is durable when it returns. A key holds one value or an ordered list of them. The engine picks its data layouts at run time, from what it measures.

It wins 70% of its [benchmarks](#results) against RocksDB, 66% against LMDB and 33% against FASTER, at the cost of more stored bytes and more code.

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

The [usage guide](docs/rust.md) covers transactions, reader threads, snapshots, checkpoints, errors, and what each sync policy promises. A store can be [encrypted](docs/encryption.md).

## Status

Supdb is before 1.0, and is taken as a git dependency: it is not on crates.io. Coding agents write the code, under the orders in [`CLAUDE.md`](CLAUDE.md).

- **Interface:** it may change before 1.0, and the [changelog](CHANGELOG.md) lists each change a caller meets.
- **Stores:** a release opens every store from `STORE_FORMAT_OLDEST` to its own format, today those 0.1.0 wrote among them. It brings an older one to its own format at the open, and an older release then refuses it.
- **Targets:** 64-bit little-endian Unix; CI covers Linux on x86-64 and ARM, and macOS. Choosing a layout at run time and encrypting a live store need Linux. The reader alone also runs in a browser. C, Python, and JavaScript bindings are on the [roadmap](ROADMAP.md).

## When not to use it

Look elsewhere, or read [the design](docs/design.md) first:

- For random writes into a store well past 10 GiB: every new byte is [written again](docs/design.md#amplification) as the store grows, more often the larger it is.
- For many threads or several processes writing: a store has [one writer and one process](docs/design.md#the-data-model-and-the-api).
- Where a restart must be quick: an open reads [every key section](docs/design.md#the-segment).
- Where [disk space](docs/design.md#amplification) matters more than reads.
- Where the tail of reads must hold on a store [several times the size of memory](docs/measurements.md#beside-lmdb-and-rocksdb-at-four-times-the-bound).
- Where a media error must not end the process: files are [read through mappings](docs/design.md#reading-through-a-mapping), and one arrives as `SIGBUS`.

## Results

![Supdb, LMDB and RocksDB from ten thousand to a million keys: loads, point reads, scans, three mixes of reads and updates and the open after a crash](docs/figures/full/latest/full-overview.svg)

| Competitor | Won | Mixed win | Level | Mixed loss | Lost |
|---|---|---|---|---|---|
| [RocksDB](https://github.com/facebook/rocksdb) | 871 | 46 | 141 | 32 | 146 |
| [LMDB](https://github.com/LMDB/lmdb) | 619 | 61 | 94 | 30 | 128 |
| [FASTER](https://github.com/microsoft/FASTER) | 145 | 55 | 82 | 40 | 124 |

A cell is won when Supdb is more than 5% ahead on average and more than 5% behind in no round. The 2,614 cells are 1,164 different measurements, counted again for each durability, configuration of the competitor and memory limit. Each is over 3 to 7 rounds, on virtual machines of 4 CPUs and 16 GB of memory, of 3 processor models counted together. Keys are sixteen digits, numbered with no gap, and values are 100 bytes, 50% of them compressible. The stores hold up to 3M keys in memory and 10M under a cgroup's limit of 1 or 1.25 GiB. A commit holds 1,000 puts in the loads and 100 updates in the mixes. Mixes A to F have the proportions of [YCSB](https://github.com/brianfrankcooper/YCSB)'s workloads and, but where their hot keys are adjacent, its draws; YCSB itself commits each write, and the rows counted here hold none of it.

Where keys are numbered Supdb can place their values by arithmetic. Over random ids it wins 76% against RocksDB, 67% against LMDB and 35% against FASTER; over numbered keys, in the same 1,934 cells of rows of the same commits, 78% against RocksDB, 74% against LMDB and 33% against FASTER. The table is of other commits.

In memory Supdb's block cache has no bound and RocksDB's is 256 MB. With Supdb's held to 256 MB as well, it wins 238 of its 295 durable rates and latencies against RocksDB there, and 238 without. Under a memory limit it wins 198 of 304 cells against RocksDB uncompressed, as it opens, and 182 of 304 against RocksDB with LZ4, as its guide recommends.

The suite also runs LMDB with a writable map and RocksDB's PlainTable, which these rows are too old to hold.

[Benchmarks](bench/README.md#what-the-readme-counts) says how the cells are counted. Every engine is [compiled](bench/ARMS.md) for one level of the processor. Supdb is built with link-time optimization, which a program [sets for itself](docs/rust.md#building), and the others, which are C and C++, without it.

Supdb loses 398 of 2,614 cells: 146 of 1,236 to RocksDB, 128 of 932 to LMDB and 124 of 446 to FASTER. It loses more than half of these kinds:

- To RocksDB: after a crash, open time from a cold cache (18 of 24) and open time (13 of 24); in the ordered load, stored bytes (14 of 20); under a held snapshot, growth of its files (12 of 12); while one thread reads and another updates, p99 commit latency (10 of 16).
- To LMDB: after a crash, open time (24 of 24) and open time from a cold cache (24 of 24); in the ordered load, stored bytes (16 of 16) and bytes written (11 of 16); under a held snapshot, growth of its files (12 of 12).
- To FASTER: while one thread reads and another updates, p99 commit latency (10 of 10), p99 read latency (9 of 10), p99.9 read latency (9 of 10), read rate (8 of 10), median read latency (7 of 10), p99.9 commit latency (6 of 6) and bytes read (4 of 4); in the shuffled load, p99 commit latency (7 of 8) and bytes read (3 of 4); in mix F, rate (6 of 10); in mix F with adjacent hot keys, rate (6 of 10).

The other 169 lost cells are of kinds it loses half of or fewer.

Under a memory limit of 1 or 1.25 GiB, with 3M to 10M keys, 0.3 to 1.1 GiB of records, Supdb loses 170 of 1,108 cells. These are its rates and latencies lost there, how many more on mixed rounds, and how far behind the farthest would still be on [another machine](bench/README.md#checking-a-claim):

| Under a memory limit | RocksDB | LMDB | FASTER |
|---|---|---|---|
| While one thread reads and another updates | 16 of 56 and 8 mixed, by over 10x | 6 of 28 and 5 mixed, by over 100x | 22 of 28 and 2 mixed, by over 10x |
| In the shuffled load | none of 16 | none of 8 | 8 of 8, by over 2x |
| In point reads | none of 32 | none of 16 | 3 of 16 |
| With eight values a key | 0 of 24 and 1 mixed | 4 of 12 | not run |
| In the mixes with adjacent hot keys | none of 48 | none of 24 | 6 of 20 and 1 mixed |
| In the ordered load | none of 16 | 2 of 8 | none of 8 |
| In scans after a burst of updates | 1 of 56 and 1 mixed | 2 of 28 | 2 of 12 and 3 mixed |
| In the mixes | none of 48 | 0 of 24 and 2 mixed | 9 of 20 and 1 mixed |

The largest store reopened after a crash holds 3M keys. With a cold cache Supdb opened it in 248 ms on the machine it was measured on, against 9.3 ms for RocksDB and 1.6 ms for LMDB.

| Most bytes on disk per byte stored | Supdb | LMDB | RocksDB | RocksDB with LZ4 | FASTER |
|---|---|---|---|---|---|
| Files after the load, any size | 2.2x | 1.2x | 4.7x | 0.6x | 87x |
| Files after the load, 1M keys and up | 2.2x | 1.1x | 1.0x | 0.6x | 2.3x |
| Growth of the files under a held snapshot, any size | 5.2x | 1.8x | 1.0x | not run | not run |

<!-- rows: bench/runs/full/20261219T134122Z-4c44eb6.json bench/runs/full/20261219T180759Z-4c44eb6.json bench/runs/ooc/20261219T114529Z-31ad7f1.json bench/runs/ooc/20261219T163730Z-31ad7f1.json -->

<!-- ids: bench/runs/full/20261202T013032Z-5488cd3.json bench/runs/ooc/20261202T072813Z-5488cd3.json bench/runs/ooc/20261202T110956Z-5488cd3.json bench/runs/full/20261204T032744Z-acf1c2a.json -->

<!-- numbered: bench/runs/full/20261201T200633Z-5488cd3.json bench/runs/ooc/20261201T124253Z-5488cd3.json bench/runs/ooc/20261201T154958Z-5488cd3.json bench/runs/full/20261204T025838Z-acf1c2a.json -->

<!-- band: bench/runs/quick/20261203T023728Z-d01d0aa.json bench/runs/quick/20261203T024128Z-d01d0aa.json bench/runs/quick/20261203T024239Z-d01d0aa.json bench/runs/quick/20261203T060428Z-8047cc6.json bench/runs/quick/20261203T060628Z-8047cc6.json bench/runs/quick/20261203T061025Z-8047cc6.json bench/runs/quick/20261203T204732Z-33eb928.json bench/runs/quick/20261203T205209Z-33eb928.json bench/runs/quick/20261204T034503Z-a7408a6.json bench/runs/quick/20261204T034539Z-a7408a6.json bench/runs/quick/20261204T034708Z-a7408a6.json bench/runs/quick/20261204T061057Z-bcdbe9b.json bench/runs/quick/20261204T061236Z-bcdbe9b.json bench/runs/quick/20261204T061430Z-bcdbe9b.json bench/runs/quick/20261204T185736Z-f22b2fc.json bench/runs/quick/20261204T190212Z-f22b2fc.json bench/runs/quick/20261204T190351Z-f22b2fc.json bench/runs/quick/20261205T004709Z-b279090.json bench/runs/quick/20261205T004839Z-b279090.json bench/runs/quick/20261205T005023Z-b279090.json bench/runs/quick/20261217T155603Z-51cbf0b.json bench/runs/quick/20261217T160406Z-51cbf0b.json bench/runs/quick/20261217T163028Z-51cbf0b.json -->

## How it chooses a layout

Each layout and path below ships in some engine, where the application picks it. Supdb picks among them itself, at run time, from what it measures, for keys whose values take at most 256 bytes together. A partition that holds one key with more keeps the first layout, and a longer value goes through the log. `Options::inline_bytes` raises that limit, and no row measures it raised.

- **Read layout:** a hash index over uncompressed records, which is how every store starts. Once the store does not fit in memory, a second copy of the same records may stand in for them: records compressed into pages, or a plain array of values where the keys are consecutive numbers and the values one length. It switches to the second once the page faults that would have saved have cost more time than building it takes, and goes back when it stops paying ([the rule](docs/design.md#how-a-form-is-chosen)). RocksDB ships the first two as its PlainTable and block-based formats, and [Berkeley DB](https://docs.oracle.com/database/bdb181/html/gsg/JAVA/accessmethods.html) the third as Queue, its method for records of a fixed length.
- **Write path:** through the write-ahead log, or appended straight to a data file. The second is taken in a store in the clear for keys that arrive above the greatest key, and begins only while the live table is empty and nothing is staged. In RocksDB an application gets it by writing sorted files with `SstFileWriter` and [ingesting them](https://github.com/facebook/rocksdb/blob/main/include/rocksdb/sst_file_writer.h).

The suite also runs Supdb with one layout choice held fixed. These are the rates and latencies the default wins, holds level or on mixed rounds, and loses against each:

| Held fixed | Won | Level or mixed | Lost |
|---|---|---|---|
| No compressed copy of the records | 90 | 380 | 43 |
| No block cache | 79 | 355 | 79 |
| A block cache of 256 MB | 27 | 306 | 11 |
| A block cache of 256 MB, or what fits the memory limit | 35 | 96 | 37 |

Against the best of these for each of 514 cells, chosen after the fact, the default takes 1.09x the time at the median and 1.48x at the 90th percentile.

## How a change is accepted

On today's suite at 10K to 300K keys, the first version can run 492 of the 1,002 cells. Of those 492, it wins 16% and today's engine 70%.

<!-- first-version: bench/runs/first-version/quick/20261219T145815Z-f0e2f38.json -->

Every change goes through [one loop](CONTRIBUTING.md#how-a-change-lands), which runs the engine against the engine before it. A change has to improve the cells it is for, and a cell it makes slower is declared or the change is refused. The losses chosen so far, and what each buys, are [listed](bench/DESIGN.md#acceptable-losses).

## How it is tested

- **Crashes:** a writer is [killed](tests/kill.rs) mid-commit, and [power is cut](tests/power.rs) at every step of a store's history, with whatever no sync covered lost or torn. Every commit its sync policy had made durable must be there after, and none in part.
- **Answers:** a [differential fuzz](tests/fuzz.rs) drives random operations over random configurations against a model.
- **Damage:** files [altered with their checksums recomputed](tests/forged.rs) must make no reader panic or hang, and are refused where a check covers what was altered.
- **Concurrency:** the [thread](scripts/tsan.sh) and [address](scripts/asan.sh) sanitizers run over the tests, the [loom](src/db/loom_models.rs) model checker over the pins, the publish, the retire lists, a shared table's stripes and a close, and the whole suite on ARM, whose memory order is weaker.
- **Unsafe code:** reading through `mmap` and sharing memory between threads without locks take a lot of it. The address sanitizer checks what the tests reach, and [Miri](ROADMAP.md) is in no gate yet.
- **Format:** a [second reader](scripts/layout.py) in Python, written from the [layout document](docs/layout.md) alone, reads every checked-in store in the clear, those 0.1.0 wrote among them, and must find in each the keys and values that were written.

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
