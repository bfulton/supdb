# Supdb

Supdb is a storage engine that selects the fastest layout for each workload. It wins most performance benchmarks, at the cost of more stored bytes and more code. Coding agents manage the necessary complexity and hill climb toward a general engine that outperforms specialists on their own terrain.

## Results

| Competitor | Won | Level | Lost |
|---|---|---|---|
| [RocksDB](https://github.com/facebook/rocksdb) | TBD | TBD | TBD |
| [LMDB](https://github.com/LMDB/lmdb) | TBD | TBD | TBD |
| [FASTER](https://github.com/microsoft/FASTER) | TBD | TBD | TBD |

Supdb currently loses TBD of TBD cells. Opening a store after a crash is slower than LMDB at every size. FASTER leads most update-heavy mixes, the update bursts, and the shuffled load.

Supdb files can be up to TBDx the size of input data, while LMDB's and RocksDB's are about TBDx, or less with compression.

The benchmark suite runs loads, point reads, scans, the six [YCSB](https://github.com/brianfrankcooper/YCSB) mixes, and crash recovery. Workloads range from 10K to 10M keys and run both in memory and out of core. All engines run in one process, interleaved, with durability matched. A cell is one measurement of one workload at one size against one competitor.

## How it selects

Each layout and path below ships in some engine, where the application picks it. Supdb picks among them itself, at run time, from what it measures:

- **Read layout:** a hash index over uncompressed records while the store fits in memory, records compressed into pages when it does not, or a plain array of values when keys are consecutive numbers. The last two are extra copies of the same records. RocksDB ships the first two as its PlainTable and block-based formats, and [Berkeley DB](https://docs.oracle.com/database/bdb181/html/gsg/JAVA/accessmethods.html) the third as Recno, each picked by the application.
- **Write path:** through the write-ahead log, or appended straight to a data file when keys arrive above the greatest key. LMDB appends this way only when the caller says the keys are in order.

## How it climbs

On today's suite, the first version wins TBD% of cells. Today's engine wins TBD%.

Every change goes through [one loop](CONTRIBUTING.md#how-a-change-lands). It ensures that a change improves the cells it targets and hurts no other. The only things a change may spend are stored bytes and recovery time.

## Prior work

The [RUM conjecture](https://openproceedings.org/2016/conf/edbt/paper-12.pdf) says an access method cannot minimize read, update, and memory overheads together, and names several layouts of the same data as a way to buy reads with updates and space. [Design Continuums](https://www.cidrdb.org/cidr2019/papers/p143-idreos-cidr19.pdf) and [Cosine](https://www.vldb.org/pvldb/vol15/p112-chatterjee.pdf) fit one parameterized key-value design to a stated workload with a cost model, and [RusKey](https://dl.acm.org/doi/10.1145/3617333) and [ArceKV](https://www.vldb.org/pvldb/vol19/p958-liu.pdf) retune an LSM-tree while it runs. [Fractured mirrors](https://www.vldb.org/conf/2002/S12P03.pdf), [Oracle Database In-Memory](https://docs.oracle.com/en/database/oracle/oracle-database/21/inmem/intro-to-in-memory-column-store.html), and [Vertica's projections](https://www.vldb.org/pvldb/vol5/p1790_andrewlamb_vldb2012.pdf) keep one table in several layouts and let the optimizer pick one per query, and [H2O](https://dl.acm.org/doi/10.1145/2588555.2610502) picks among row, column, and column-group layouts from the queries it sees. Berkeley DB and RocksDB ship several layouts, and the application picks one per database or column family; [OctopusDB](https://www.cidrdb.org/cidr2011/Papers/CIDR11_Paper25.pdf) and [Evolutionary Data Systems](https://arxiv.org/abs/1706.05714) proposed one engine that holds several at once. [Jitskit](https://arxiv.org/abs/2605.24096) fits the engine to the workload at build time, from a stated spec: coding agents write one new key-value store per workload. Supdb fits it at run time, in one engine, from what it measures, because a deployment rarely knows its workload and its workload changes. Nothing migrates between designs, and the price is the one the conjecture names: space and updates.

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
db.close()?;
```

Usage guide: [Rust](docs/rust.md). C, Python, and JavaScript are on the [roadmap](ROADMAP.md).

## Documentation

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
