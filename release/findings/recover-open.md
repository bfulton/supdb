# The open after a killed shuffled load, against the freeze

Found by the measurement's first row (quick, numbered keys, at `87b88c05`
on the 2.30GHz class): `recover-shuffled open_ms` of the durable arms read
1.3x to 1.9x the freeze's (`b3a043dc`) at thirty thousand keys and above,
153-179 ms against 76-119 at three hundred thousand, the ordered open
level. The gate had withheld those cells on the host's floor.

`C` is the suite's `bench` at `b3a043dc`, `H` at `87b88c05`, `F` at the
commit of this file, each `cargo build --release --bin bench` in a
worktree of its own; the machine is this session's (`Intel(R) Xeon(R)
Processor @ 2.10GHz`, four cores).

## Whether

`B ab --arms supdb,lmdb --size 300000 --passes recover --reps 3`, the two
binaries alternated in one sitting, the median of each run's three reps:

| | `recover-shuffled open_ms` | `recover open_ms` | LMDB's opens |
|---|---|---|---|
| `C`, three runs | 98, 98, 102 | 63, 66, 67 | 0.18-0.21 |
| `H`, three runs beside them | 172, 173, 183 | 67, 68, 72 | 0.18-0.24 |
| `C`, six runs, the order alternated | 99, 100, 103, 105, 119, 124 | 66, 66, 69, 70, 72, 72 | 0.19-0.26 |
| `F`, beside them | 102, 103, 105, 106, 108, 143 | 70, 71, 72, 73, 82, 85 | 0.19-0.29 |

The ordered open reads some 2.5 ms of 70 over the freeze's, in 31 of the
40 runs of the day's sittings, `H`'s among them: under a tenth, where one
machine does not resolve a cell, and not this fix's. By the calls it makes
it is the freeze's open: `strace -f -tt -T -y` over the pass reads the same
ten fsyncs, seven fdatasyncs, two renames and four unlinks in the same
order from the kill to the next load, one mapping more, and callgrind
163.6M instructions against 162.9M. The measurement's pair on its host
reads it next.

## Why, by counts

`valgrind --tool=callgrind --collect-atstart=no
--toggle-collect='<supdb::db::Db>::open'
--dump-after='<supdb::db::Db>::open' --callgrind-out-file=cg.out B ab
--arms supdb,lmdb --size 300000 --passes recover --reps 1`: a dump an
open, `cg.out.1` the ordered store's and `cg.out.2` the shuffled one's,
read by function with `recover-open/cgself.py A B` and by line with
`recover-open/cglines.py DUMP replay_frames SRC`.

| the shuffled open | instructions |
|---|---|
| `C` | 214,685,115 |
| `H` | 262,872,262 |
| the walk ahead not made for an empty temp name | 217,843,294 |
| and the log walked where it lies, the headers read behind the walk | 222,882,732 |

The ordered open reads 162.9M at `C` and 163.6M at the fix.

What the killed store holds at three hundred thousand keys: one segment,
an empty `direct-00000000.tmp` (the file made ahead of the first run,
`Options::run_spare`), and two log files the open replays, 33.6 MB and
6.7 MB.

1. **A walk of the whole log ahead of the replay, for the empty temp
   name.** `Db::log_named_past_runs` walks the log touching nothing
   before the open takes a run into a piece, and asked only whether a
   `direct-` name was listed. Every store has the empty one. Of the 48.2M
   instructions the open gained, 36.4M were that walk's and 18.1M its
   checksums; and it mapped, copied and unmapped both files a second time.
   The open leaves an empty temp name as found until it has taken the
   store, so no walk ahead is owed for it.
2. **The replay's copy.** `wal_unlay` copied each file's stream out from
   around its page headers into a buffer the size of the file. A print of
   the time and the thread's faults around it (a scratch probe, at
   `39b7ab52` with fix 1): 19-23 ms and 8,440 faults for the 33.6 MB file,
   3.6-4.6 ms and 1,660-1,694 for the 6.7 MB one. Callgrind does not see
   it: 217.8M instructions against the freeze's 214.7M with the open still
   131-143 ms against 98-103.
3. **The page headers read ahead of the walk.** `Wal::durable_named`
   mapped each log file for its headers before the replay: 15-18 ms for
   the two files, 319 faults (a scratch probe, at `39b7ab52` with fixes 1
   and 2). Read through the replay's own mapping ahead of its walk, 12.5-
   14.5 ms for the larger file and 2.7-3.9 ms for the smaller, 260 and 57
   faults; behind the walk, 0.26-0.41 ms and 0.05-0.13 ms, and the walk no
   slower for going first, 55-83 ms either way (`recover-open/
   open-probe.diff` applied to `F`, `SUPDB_PROBE_OPEN=ahead B ab ...`
   against `SUPDB_PROBE_OPEN=1`, twelve opens of each). Why the first pass
   over a mapping costs fifty microseconds a fault when it reads a line a
   page, and nothing measurable when the walk makes it, was not found.

Two shapes of the walk were tried before the one that landed, each held
to the same test: a window over the stream (the bytes between headers
copied into one buffer, let go behind each batch), 224.7M instructions and
111-126 ms; and the walk where the file lies, 230.9M at first, 224.7M with
the page's end kept across records, 222.9M with the frame read out of a
slice of the page. The window and the walk in place read the same open in
time while the headers were still read ahead of them, which is what said
the copy was not the last of it.

## What it costs by count

`COST_DIR=DIR sh scripts/cost.sh 39b7ab52` at `F`: every probe level but
`merge`, an open's replay among its work, +7.78 instructions an operation:
`Wal::replay_frames` +20.3, `Laid::gather` +3.3, `Wal::named_in` +1.4 and
`Laid::left` +0.8, against libc's copy -12.3, `wal_pages_durable` -2.9,
its memset -1.2, `free` -1.0 and `wal_unlay` -0.9. The walk in place
spends on which frame lies whole in its page more than the copy spent in
instructions, and the copy's faults were never in the count. Red by those
four names.

## The fixes

- `Db::log_named_past_runs` asks whether a range's name or a temp name
  that holds something is listed; the open counts the walks ahead it makes
  (`SealWaits::log_dry_walks`).
- `Wal::replay_frames` walks a paged file where it lies (`Laid`): a frame
  whole in its page is read there, one that crosses a page's end is
  gathered aside until its batch applies, and a batch's checksum is taken
  a stretch at a time (`block::crc32_resume`).
- `Wal::replay` reads the file's page headers through its own mapping,
  behind the walk; the files past where the log ended, which no replay
  reads, keep `Wal::durable_named`.

## Tests, each with its mutants

- `db::wal_frames::a_paged_log_walked_where_it_lies_is_its_stream_walked`:
  the walk in place against the walk of the stream copied out, over seven
  logs (the empty key, the empty value, deletes, frames that cross a
  page's end in their bodies and in their headers, commits that end a
  page), whole, at every cut of the last two pages and cuts across the
  rest, and with a bit changed 2,800 times; and the walk copies what
  crosses a page's end and nothing else. Mutants, each red: the step past
  a header left out (in the walk, in the gather, in the checksum, at the
  file's start); the stream's length counting headers; a gathered record
  read from the file; the answer a page too far, and the next batch
  begun inside a header, which no log killed until one was built to end
  its commits at a page's end; the page's end left stale behind a header
  and behind a frame, and a frame that ends its page sent to the gather,
  which answer the same and are held by the count of copies.
- `tests/runlog.rs`
  `an_open_walks_its_log_ahead_only_where_a_run_or_a_range_stands`: none
  beside an empty temp name, one with a run standing. Mutants: the old
  question (1 where 0); never asking (0 where 1, and the run's damage test
  finds the directory changed).
- `damage_a_header_names_is_refused_beside_an_empty_temp_name_and_nothing_touched`:
  the refusal the replay itself makes, the directory byte for byte as
  found. Mutants: the headers not read by the replay (the store opens);
  the empty temp name removed before the replay (the directory changed).
- `a_synced_commit_gone_from_a_loose_file_is_refused_by_a_later_files_headers`:
  three log files, the first two left loose, a sync with the third live,
  the first file's tail then gone. The walk ends at the second file and
  the third is never walked: only its headers say what the cut took. No
  test held that read before; with it left out, every test of the
  run-log binary passed and this store opened without its synced commits.
