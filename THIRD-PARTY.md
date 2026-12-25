# Third-party parts

What this repository links, builds or carries that others wrote, with each
part's licence. Supdb itself is [MIT](LICENSE).

## In the library

| part | licence |
|---|---|
| `lz4_flex` | MIT |
| `memmap2` | MIT or Apache-2.0 |
| `libc` | MIT or Apache-2.0 |

None of them brings another. The browser module that `web/build.sh` makes
holds `lz4_flex` alone of these, and the JavaScript in `web/` holds nothing of
others'. Every build carries Rust's standard library, MIT or Apache-2.0.

## In the tests

`ring` (Apache-2.0 and ISC) is the cipher the tests and the examples hand the
store. `loom` (MIT) is linked under `--cfg loom` alone.
The fuzzers under `fuzz/`, a workspace of their own, link `libfuzzer-sys` (MIT
or Apache-2.0, and NCSA for the libFuzzer it carries).

## In the benchmark suite

The suite is a crate of its own that is not published. No build of the library
links any of this.

| part | licence | from |
|---|---|---|
| RocksDB | Apache-2.0 or GPL-2.0 | `librocksdb-sys` (MIT, Apache-2.0 and BSD-3-Clause), through `rocksdb` (Apache-2.0) |
| LMDB | OpenLDAP 2.8 | `lmdb-master-sys` (Apache-2.0), through `heed` (MIT) |
| LMDB 1.0, for the encrypted roster | OpenLDAP 2.8 | `lmdb-master3-sys` (Apache-2.0) |
| FASTER | MIT | fetched by `bench/scripts/faster.sh`, its `LICENSE` with it |
| LZ4 | BSD-2-Clause | `lz4-sys`, through `lz4` (both MIT) |
| LZAV | MIT | `bench/vendor/lzav/lzav.h`, the one source of others' in this tree |
| `libc`, `memmap2`, `serde`, `serde_json`, `cc` | MIT or Apache-2.0 | |
| `ring` | Apache-2.0 and ISC | |
| `snap`, `zstd`, for one example | BSD-3-Clause | |

It also links the host's C++ runtime; for FASTER, its libaio, oneTBB and
libuuid; and for the encrypted roster, its OpenSSL.

## The rest

`cargo tree --locked --prefix none -f '{p} {l}'` prints every crate behind
these with its licence, and prints the suite's from `bench/`.
