# The writer's device reads at a rotation, against the freeze

Found by the measurement's bounded comparison (three million keys, both
bounds, both key shapes, sixteen alternated sittings of `4485d54e` and the
freeze, `b3a043dc`): no timed cell worse, and one count, the same in every
sitting of each binary. The operating thread's device bytes read an
operation (`read_bytes_per_op`, the thread's `/proc/thread-self/io`) read
0.049-0.055 in the shuffled load against 0.012, and 0.073-0.080 against
0.017-0.024 in the lag sweep's full rewrite. Four times the freeze's, and
small: 160 KB over a load of three million keys.

`C` is the suite's `bench` at `b3a043dc`, `H` at `4485d54e`, `F` at the
commit of this file; the machine is this session's (`Intel(R) Xeon(R)
Processor @ 2.10GHz`, four cores).

## Whether

`B ab --arms supdb,lmdb-nordahead --size 3000000 --bound 1342177280
--passes load,lag --ops-div 10 --reps 1`, supdb's column, and `F` by `B ab
--arms supdb,supdb ... --passes lag`:

| `read_bytes_per_op` | shuffled load | burst at 100% | burst at 10% | burst at 1% |
|---|---|---|---|---|
| `C` | 0.0137 | 0.0182 | 0 | 0.1365 |
| `H` | 0.0560 | 0.0789 | 0.0607 | 0 |
| `F` | 0.0137, 0.0150 | 0.0182 | 0.0152 | |

Over the load's three million operations `C`'s figure is ten reads of
4,096 bytes and `H`'s ten of 16,384. A burst's figure is a rotation or
none by where the rotation falls.

## Why, by the kernel's trace

The kernel's tracing mounted (`mount -t tracefs nodev
/sys/kernel/tracing`), every read handed to the block layer recorded with
its thread and its kernel stack (`events/block/block_bio_queue`, filter
`rwbs ~ "R*"`, trigger `stacktrace if rwbs ~ "R*"`), over `H`'s pass: 47
reads on the writer's thread in the two arms' processes, 46 of them of 32
sectors by one stack, `ksys_read` to `filemap_read` to
`page_cache_ra_order` to `ext4_mpage_readpages`, at two sectors by turns,
the heads of the two log files a store recycles. Under `strace -f -y -e
trace=read` over `bench/examples/load_only.rs supdb 1000000 1 shuffled`,
`H` makes one `read(spare-0000000N, 8)` a rotation and `C` none.

`Wal::recycle` reads the spare's first eight bytes to learn whether the
file is laid in pages (a spare of the kind before is cut to nothing, the
log's pages), through an open of its own. The spare's head is out of the
page cache by then: the log drops its synced frames behind it
(`the_wal_drops_its_synced_frames_from_the_page_cache`). So the read goes
to the device, and the kernel reads ahead of a buffered read by default:
four pages for these eight bytes. At `C` nothing read the spare, and the
header's write, a write into part of a page the cache did not hold, read
that one page. One device read a rotation either way, of four pages where
it was one, in core as under a bound: the count is a bounded row's because
only a bounded row records it.

## The fix

The open that reads the eight bytes is advised that its reads are random
(`vault::File::read_none_ahead`, `POSIX_FADV_RANDOM`): the read takes the
one page, and the header's write lands in it.

## The test, with its mutant

`tests/db.rs` `a_rotation_reads_one_page_of_the_spare_it_takes`: a store
that recycles its log, its spare synced and dropped from the page cache as
a longer run leaves it, each held as a premise by the kernel's count
(`mincore`); after the rotation that takes the spare, the file's first
page is the cache's and the seven after it are not. With the advice taken
out, `3 pages past the spare's first read from the device`. Linux's, and
not under emulation, where no kernel answers.

## On the measurement's host, at ten million keys

The measurement took one sitting of `F` in the boot that held a sitting
of `H` and one of the freeze (`bench ab --arms supdb,lmdb-nordahead --size
10000000 --bound 1073741824 --ops-div 10 --reps 3 --keys numbered` with
the bounded row's passes, supdb first in all three). supdb's
`read_bytes_per_op` in the shuffled load, by rep: 0.02, 0.02, 0.01 at `F`,
0.03, 0.02, 0.01 at the freeze, 0.06, 0.05, 0.05 at `H`.

`H`'s sitting had read the lag sweep's bursts at 0.75x to 0.87x of the
freeze's with the control at 0.94x, and the rotation's read was offered as
the reason. It is not shown to be: by rep the bursts' faults, refaults and
background reads were level between `H` and the freeze, the device
answered a read in 0.66-1.7 ms in `H`'s sitting against 0.46-0.73, and
LMDB read 0.77-0.97x across that sitting's cells. `F`'s bursts read 0.97x,
0.98x and 1.03x of the freeze's at 1%, 10% and 100% (LMDB 0.93x, 0.99x,
1.00x), and the lag pass alone here, the two suites by turns, read the
10% burst level and the full rewrite within a twentieth. Between `H`'s
sitting and `F`'s both the commit and the machine's hour changed, so the
sitting is what the counts point at, and one read a rotation, a rotation
a quarter of a million updates, could not carry a fifth of a burst.

