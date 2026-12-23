# Supdb

[![main](https://github.com/bfulton/supdb/actions/workflows/main.yml/badge.svg?branch=main)](https://github.com/bfulton/supdb/actions/workflows/main.yml)

Supdb is an embedded storage engine for Rust that selects the fastest layout for each workload. It wins most performance benchmarks, at the cost of more stored bytes and more code. Coding agents manage the necessary complexity and hill climb toward a general engine that outperforms specialists on their own terrain.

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
| [LMDB](https://github.com/LMDB/lmdb) | 619 | 61 | 94 | 30 | 126 |
| [FASTER](https://github.com/microsoft/FASTER) | 145 | 55 | 82 | 40 | 124 |

Supdb currently loses 396 of 2,612 cells. Opening a store after a crash is slower than LMDB at every size. FASTER leads when one thread reads while another updates, in the shuffled load, and in about half the update-heavy mixes. On a store four times larger than memory, LMDB leads point reads of [values that do not compress](docs/measurements.md#beside-lmdb-and-rocksdb-at-four-times-the-bound).

Supdb files can be up to 2.2x the size of input data, while LMDB's are up to 1.1x and RocksDB's up to 1.0x, or less with compression. Keys written in no order also cost Supdb more bytes written to the device than RocksDB, and keys loaded in order fewer.

<!-- rows: bench/runs/full/20261219T134122Z-4c44eb6.json bench/runs/full/20261219T180759Z-4c44eb6.json bench/runs/ooc/20261219T114529Z-31ad7f1.json bench/runs/ooc/20261219T163730Z-31ad7f1.json -->

The benchmark suite runs loads, point reads, scans, mixes in [YCSB](https://github.com/brianfrankcooper/YCSB)'s proportions that commit a hundred writes at a time, YCSB's own workloads, which commit each write, and crash recovery. The rows counted here hold none of YCSB's own. Workloads range from 10K to 10M keys and run both in memory and out of core. Keys are 16 bytes and values 100, on a machine of four cores. The keys above are consecutive numbers, whose values Supdb can place by arithmetic; [random ids](docs/figures/full/latest-ids/full-overview.svg), whose values it cannot, are run beside them. All engines run in one process, interleaved, with durability matched. A cell is one measurement of one workload at one size against one competitor. Supdb wins a cell when it is more than 5% ahead on average and more than 5% behind in no round, and a mixed win is ahead on average with a round more than 5% behind. Losses mirror these, and the rest are level.

## How it selects

Each layout and path below ships in some engine, where the application picks it. Supdb picks among them itself, at run time, from what it measures:

- **Read layout:** a hash index over uncompressed records while the store fits in memory, records compressed into pages when it does not, or a plain array of values when keys are consecutive numbers. The last two are extra copies of the same records. RocksDB ships the first two as its PlainTable and block-based formats, and [Berkeley DB](https://docs.oracle.com/database/bdb181/html/gsg/JAVA/accessmethods.html) the third as Recno, each picked by the application.
- **Write path:** through the write-ahead log, or appended straight to a data file when keys arrive above the greatest key. LMDB appends this way only when the caller says the keys are in order.

## How it climbs

On today's suite at 10K to 300K keys, the first version wins 8% of cells, and today's engine wins 72%.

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
