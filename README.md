# Supdb

[![main](https://github.com/bfulton/supdb/actions/workflows/main.yml/badge.svg?branch=main)](https://github.com/bfulton/supdb/actions/workflows/main.yml)

Supdb is an embedded storage engine for Rust that picks its data layouts at run time, from what it measures. It wins most of its [benchmarks](#results) against RocksDB and LMDB and no more than half against FASTER, at the cost of more stored bytes and more code. Coding agents manage the necessary complexity and hill climb toward a general engine that outperforms specialists on their own terrain.

A key holds one value or an ordered list of them. The store is a log-structured merge-tree read through `mmap`, with one writer, any number of reader threads, snapshots, atomic batches, and a commit that is durable when it returns.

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
db.scan_prefix(b"user:", 100, |key, value| println!("{key:?} {value:?}"))?;
db.close()?;
```

The [usage guide](docs/rust.md) covers transactions, reader threads, snapshots, checkpoints, errors, and what each sync policy promises. A store can be [encrypted](docs/encryption.md).

The engine runs on little-endian Unix; CI covers Linux on x86-64 and ARM, and macOS. Choosing a layout at run time and encrypting a live store need Linux. The reader alone also runs in a browser. C, Python, and JavaScript bindings are on the [roadmap](ROADMAP.md).

## Results

![Supdb, LMDB and RocksDB from ten thousand to a million keys: loads, point reads, scans, three mixes of reads and updates and the open after a crash](docs/figures/full/latest/full-overview.svg)

| Competitor | Won | Mixed win | Level | Mixed loss | Lost |
|---|---|---|---|---|---|
| [RocksDB](https://github.com/facebook/rocksdb) | 871 | 46 | 141 | 32 | 146 |
| [LMDB](https://github.com/LMDB/lmdb) | 619 | 61 | 94 | 30 | 128 |
| [FASTER](https://github.com/microsoft/FASTER) | 145 | 55 | 82 | 40 | 124 |

A cell is won when Supdb is more than 5% ahead on average and more than 5% behind in no round. The 2,614 cells are 1,164 different measurements, counted again for each durability, configuration of the competitor and memory limit. The stores hold up to 3M keys in memory and 10M under a limit of 1 or 1.25 GiB, on machines of 4 CPUs, and a commit holds 1,000 puts in the loads and 100 updates in the mixes. Mixes A to F have the proportions of [YCSB](https://github.com/brianfrankcooper/YCSB)'s workloads and, but where their hot keys are adjacent, its draws; YCSB itself commits each write, and the rows counted here hold none of it. [Benchmarks](bench/README.md#what-the-readme-counts) says how they are run, and every engine is [one build](bench/ARMS.md) with link-time optimization, which a program [sets for itself](docs/rust.md#building).

Supdb loses 398 of 2,614 cells: 146 of 1,236 to RocksDB, 128 of 932 to LMDB and 124 of 446 to FASTER. It loses more than half of these kinds:

- To RocksDB: after a crash, open time from a cold cache (18 of 24) and open time (13 of 24); in the ordered load, stored bytes (14 of 20); under a held snapshot, growth of its files (12 of 12); while one thread reads and another updates, p99 commit latency (10 of 16).
- To LMDB: after a crash, open time (24 of 24) and open time from a cold cache (24 of 24); in the ordered load, stored bytes (16 of 16) and bytes written (11 of 16); under a held snapshot, growth of its files (12 of 12).
- To FASTER: while one thread reads and another updates, p99 commit latency (10 of 10), p99 read latency (9 of 10), p99.9 read latency (9 of 10), read rate (8 of 10), median read latency (7 of 10), p99.9 commit latency (6 of 6) and bytes read (4 of 4); in the shuffled load, p99 commit latency (7 of 8) and bytes read (3 of 4); in mix F, rate (6 of 10); in mix F with adjacent hot keys, rate (6 of 10).

The other 169 lost cells are of kinds it loses half of or fewer.

Under a memory limit of 1 or 1.25 GiB, with 3M to 10M keys, 0.3 to 1.1 GiB of records, Supdb loses 170 of 1,108 cells. These are its rates and latencies lost there, how many more on mixed rounds, and the farthest behind any of them is:

| Under a memory limit | RocksDB | LMDB | FASTER |
|---|---|---|---|
| While one thread reads and another updates | 16 of 56 and 8 mixed, 0.033x at 3M | 6 of 28 and 5 mixed, 0.002x at 3M | 22 of 28 and 2 mixed, 0.016x at 3M |
| In the shuffled load | none of 16 | none of 8 | 8 of 8, 0.16x at 3M |
| In point reads | none of 32 | none of 16 | 3 of 16, 0.32x at 3M |
| With eight values a key | 0 of 24 and 1 mixed, 0.67x at 10M | 4 of 12, 0.46x at 10M | not run |
| In the mixes with adjacent hot keys | none of 48 | none of 24 | 6 of 20 and 1 mixed, 0.49x at 3M |
| In the ordered load | none of 16 | 2 of 8, 0.58x at 10M | none of 8 |
| In scans after a burst of updates | 1 of 56 and 1 mixed, 0.76x at 10M | 2 of 28, 0.58x at 10M | 2 of 12 and 3 mixed, 0.58x at 10M |
| In the mixes | none of 48 | 0 of 24 and 2 mixed, 0.86x at 3M | 9 of 20 and 1 mixed, 0.62x at 3M |

The largest store reopened after a crash holds 3M keys. With a cold cache Supdb opens it in 248 ms, against 9.3 ms for RocksDB and 1.6 ms for LMDB.

| Most bytes on disk per byte stored | Supdb | LMDB | RocksDB | RocksDB with LZ4 | FASTER |
|---|---|---|---|---|---|
| Files after the load, any size | 2.2x | 1.2x | 4.7x | 0.6x | 87x |
| Files after the load, 1M keys and up | 2.2x | 1.1x | 1.0x | 0.6x | 2.3x |
| Growth of the files under a held snapshot, any size | 5.2x | 1.8x | 1.0x | not run | not run |

<!-- rows: bench/runs/full/20261219T134122Z-4c44eb6.json bench/runs/full/20261219T180759Z-4c44eb6.json bench/runs/ooc/20261219T114529Z-31ad7f1.json bench/runs/ooc/20261219T163730Z-31ad7f1.json -->

## How it selects

Each layout and path below ships in some engine, where the application picks it. Supdb picks among them itself, at run time, from what it measures:

- **Read layout:** a hash index over uncompressed records while the store fits in memory, records compressed into pages when it does not, or a plain array of values when keys are consecutive numbers. The last two are extra copies of the same records. RocksDB ships the first two as its PlainTable and block-based formats, and [Berkeley DB](https://docs.oracle.com/database/bdb181/html/gsg/JAVA/accessmethods.html) the third as Recno, each picked by the application.
- **Write path:** through the write-ahead log, or appended straight to a data file when keys arrive above the greatest key. LMDB appends this way only when the caller says the keys are in order.

The suite also runs Supdb with one layout choice held fixed. These are the rates and latencies the default wins, holds level or on mixed rounds, and loses against each:

| Held fixed | Won | Level or mixed | Lost |
|---|---|---|---|
| No compressed copy of the records | 90 | 380 | 43 |
| No block cache | 79 | 355 | 79 |
| A block cache of 256 MB | 27 | 306 | 11 |
| A block cache of 256 MB, or what fits the memory limit | 35 | 96 | 37 |

Against the best of these for each of 514 cells, chosen after the fact, the default takes 1.09x the time at the median and 1.48x at the 90th percentile.

## How it climbs

On today's suite at 10K to 300K keys, the first version can run 492 of the 1,002 cells. It wins 16% of those, and today's engine wins 70%.

<!-- first-version: bench/runs/first-version/quick/20261219T145815Z-f0e2f38.json -->

Every change goes through [one loop](CONTRIBUTING.md#how-a-change-lands). It ensures that a change improves the cells it targets and hurts no other. The only things a change may spend are stored bytes and recovery time.

## How it is tested

- **Crashes:** a writer is [killed](tests/kill.rs) mid-commit, and [power is cut](tests/power.rs) at every step of a store's history, with whatever no sync covered lost or torn. Every acknowledged commit must be there after.
- **Answers:** a [differential fuzz](tests/fuzz.rs) drives random operations over random configurations against a model.
- **Damage:** files [altered with their checksums recomputed](tests/forged.rs) must be refused or read right, by every reader.
- **Concurrency:** the thread sanitizer runs over the engine, and the tests also run on ARM's weaker memory order.

## Prior work

The [RUM conjecture](https://openproceedings.org/2016/conf/edbt/paper-12.pdf) says an access method cannot minimize read, update, and memory overheads together, and names several layouts of the same data as a way to buy reads with updates and space. [Design Continuums](https://www.cidrdb.org/cidr2019/papers/p143-idreos-cidr19.pdf) and [Cosine](https://www.vldb.org/pvldb/vol15/p112-chatterjee.pdf) fit one parameterized key-value design to a stated workload with a cost model, and [RusKey](https://dl.acm.org/doi/10.1145/3617333) and [ArceKV](https://www.vldb.org/pvldb/vol19/p958-liu.pdf) retune an LSM-tree while it runs. [Fractured mirrors](https://www.vldb.org/conf/2002/S12P03.pdf), [Oracle Database In-Memory](https://docs.oracle.com/en/database/oracle/oracle-database/21/inmem/intro-to-in-memory-column-store.html), and [Vertica's projections](https://www.vldb.org/pvldb/vol5/p1790_andrewlamb_vldb2012.pdf) keep one table in several layouts and let the optimizer pick one per query, and [H2O](https://dl.acm.org/doi/10.1145/2588555.2610502) picks among row, column, and column-group layouts from the queries it sees. Berkeley DB and RocksDB ship several layouts, and the application picks one per database or column family; [OctopusDB](https://www.cidrdb.org/cidr2011/Papers/CIDR11_Paper25.pdf) and [Evolutionary Data Systems](https://arxiv.org/abs/1706.05714) proposed one engine that holds several at once. [Jitskit](https://arxiv.org/abs/2605.24096) fits the engine to the workload at build time, from a stated spec: coding agents write one new key-value store per workload. Supdb fits it at run time, in one engine, from what it measures, because a deployment rarely knows its workload and its workload changes. Nothing migrates between designs, and the price is the one the conjecture names: space and updates.

## Documentation

- [Usage](docs/rust.md) and [encryption](docs/encryption.md): the API and what it promises.
- [Design](docs/design.md): how the engine works, and why.
- [Measurements](docs/measurements.md): what each design decision stands on, each as a command at a commit.
- [Benchmarks](bench/DESIGN.md): how each number is measured.
- [File format](docs/layout.md): the byte layout of a store's files.
- [Glossary](docs/glossary.md): the terms the code and the documents share.
- [Browser reader](web/README.md): reading a published file from a browser, over HTTP or [S3](https://docs.aws.amazon.com/AmazonS3/latest/userguide/Welcome.html).
- [Roadmap](ROADMAP.md): open work.

## Developing

```sh
cargo supdev setup     # install what the checks need
cargo supdev check     # run the checks; CI runs the same groups
```

[`CONTRIBUTING.md`](CONTRIBUTING.md) says how a change lands. The rules for working on the code are in [`CLAUDE.md`](CLAUDE.md), and the benchmark suite's are in [`bench/CLAUDE.md`](bench/CLAUDE.md).

## License

MIT. See [`LICENSE`](LICENSE).
