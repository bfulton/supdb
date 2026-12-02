# Measurement log at 87b88c05

The commit under measurement is `87b88c05` (the head of
`claude/supdb-pretag-coordination-4qj5t4` when read, 2026-11-30T13:57Z). The
freeze it is read against is C0 = `b3a043dc`, whose rows and floor are on
`release-measure` under `measure/` (its `LOG.md` is the model for this one).
Runs are from a detached worktree of `87b88c05` at `/home/user/m87` (nothing
tracked changed; `git status --porcelain --untracked-files=no` empty); rows,
logs and each run's TMPDIR under `/home/user/base`. Times are UTC.

Host class (`bench machine`): `x86_64/intel-r-xeon-r-processor-2.30ghz/4c/16g/hypervisor`,
kernel 6.18.44-fc-v880, 16,473,316 kB; cgroup v1 memory mount, the shell's
group limited at 14,338,371,584 bytes, hierarchical; `/dev/vda` ext4, no swap.
C0's rows of this class are the quick numbered row `20261128T110128Z`, the
two full rows and the floor; its encrypted row and its three bounded rows are
of the 2.10GHz class, and it has no quick row of ids and no bounded row of
ids under 1 GiB.

Binary stamp (`bench stamp`): `87b88c05a585e57133ad2f6479e40dce61395217`, no
`-dirty`, rustc 1.100.0. Built with `cd bench && cargo build --release --bin bench`
(cargo reported 7m 24s).

The environment of this container carries two variables the run sheet's
check (`env | grep -E '^(SUPDB_|...)'` must print nothing) trips on,
`SUPDB_AWS_ACCESS_KEY` and `SUPDB_AWS_SECRET_KEY`, set by the environment's
configuration. Nothing in the tree reads either name. Every command below
ran with both unset (`unset` in the run's shell), and the check printed
nothing in that shell.

Reading a row: `python3 -I measure/tools/cmp.py ROW [--c0 C0ROW --floor PAIRS NAME]`
(its header says what each list is). The cells pull request #49 stepped
are named and not compared: every mix of both families (`ycsb-*`,
`ycsbs-*`, the read-through before each), `read-cold` (new) and the load's
`device_bytes_per_byte` (read at the device).

## 0. Set-up and smokes

- `sh scripts/deps.sh`: `all deps ready: rust node libclang faster`; FASTER
  fetched at the pin (PIN = COMMIT = 332ea7da).
- `sh scripts/ooc.sh --prove-red`, 2026-11-30T14:06:29Z:
  `ooc.sh: the gate fired on a bound of 67108864 bytes (exit 1), as it must`
  (`measure/logs/smoke-red.out`).
- `./target/release/bench run --scale quick --top 10000 --bottom 10000 --reps 1 --out /home/user/base/smoke`,
  2026-11-30T14:06:29Z to 14:07:22Z: every arm opened once, row
  `measure/smoke-quick-20261130T140630Z-87b88c0.json` (a smoke, not a row
  of the series).

Rows are kept at the run sheet's `$BASE/rows/...` paths (`BASE=/home/user/base`)
and copied here under `measure/rows/` at the same relative path.

## 1. Quick row, numbered keys

- Command: `cd /home/user/m87 && TMPDIR=/home/user/base/tmp/quick-num sh scripts/check.sh quick`
- Start 2026-11-30T14:15:53Z, group ended 14:41:53Z (26 minutes), exit 1 at
  its gate. No kill. The row is whole; the group stopped at the gate, so
  there is no `all checks passed: quick` line and no figures were drawn.
- Row: `measure/rows/quick/20261130T141553Z-87b88c0.json` (15 arms, to 300,000 keys, 5 reps).
- Gate (`measure/logs/quick-num-gate.txt`), 10 prior rows of this class:
  - `host: OUT OF BAND -- mem-floor ops_per_s median 5822628 against the window's medians [6962337, 21764407]`
  - `REGRESSED: 40 of 2288 quantities are worse than every row in the window; 18 withheld from the machine`
  - The 40: the load's `device_bytes_per_byte` in 39 cells, every supdb arm
    and three comparators at every rung, which is the quantity #49 moved to
    the device's counter (a definition step, the window being of the old
    counter), and the mem-floor itself. The 18 withheld: `recover-shuffled`
    `open_ms` of supdb arms. 17 flagged better (LMDB's device bytes, 13 mixes).
  - One `read-cold` pass took its second attempt (supdb-noadvice at 30,000); none refused.
- Against C0's row of this class (`release-measure:measure/rows/quick/20261128T110128Z-b3a043d.json`),
  floor `floor-supdb-core-numbered`: `measure/cmp/quick-num.txt`.
  - Controls. Floors, ours over C0's: mem 0.56x, wal 0.87x, page 0.96x,
    scan 1.25x. Comparators' rate cells: median 0.96x, tenth to ninetieth
    percentile 0.76x to 1.16x; 22 of 456 comparator cells with every rep apart.
  - (a) comparators ahead, every rep apart, 56 cells: bytes on disk and
    device bytes a byte stored (LMDB 0.84-0.99x of ours, RocksDB 0.75-0.82x)
    and the recovery opens (LMDB's 0.1-1 ms against 3-173 ms) at every rung
    in both groups, 48 cells; FASTER over the held arm in 8: `read-cold` at
    10,000 (1.18x), `ycsbs-B`, `-D`, `-F` at 10,000 (1.88x, 1.29x, 1.57x),
    `ycsb-F` at 100,000 and 300,000 (1.62x, 1.45x), `ycsbs-D`, `-F` at
    100,000 (1.18x, 1.26x). No rate cell of LMDB's or RocksDB's.
  - (b) worse, 39 cells past the floor with reps apart, 31 of them the
    recovery opens. One family holds across arms and rungs:
    `recover-shuffled` `open_ms` of the durable supdb arms, 1.3-1.9x C0's
    at 30,000, 100,000 and 300,000 keys (`supdb` at 300,000: 153-179 ms
    in 5 reps against 76-119 here, and against 90-125 in C0's full row of
    this class), RocksDB's open level (0.91-1.29x, reps overlapping);
    `supdb-ingest` 1.2-1.6x at the same rungs. LMDB's open is no control
    for it: it reads two shapes, 0.1 ms or 0.9 ms, in C0's rows and 0.9 ms
    in every rep here. The ordered `recover` open is level. The other
    8 cells are single arms at single rungs (point reads at 30,000 and
    100,000, 0.76-0.85x) beside comparators leaning the same way.
  - (c) better, 4 cells, single arms at single rungs
    (`supdb-settle` read at 10,000 1.43x, `supdb-nozpages` scan-mixed on
    two threads at 300,000 1.17x): nothing that holds across arms.
  - Stepped and not compared: 712 cells of the mixes, 60 of the load's
    device bytes; `read-cold` is new (60 cells).

## 2. Quick row, ids

- Command: `cd /home/user/m87 && TMPDIR=/home/user/base/tmp/quick-ids KEYS=ids sh scripts/check.sh quick`
- Start 2026-11-30T14:43:05Z, group ended 15:11:09Z (28 minutes), exit 0,
  verdict line `all checks passed: quick`. No kill. One `read-cold` pass
  took its second attempt; none refused.
- Row: `measure/rows/quick/20261130T144306Z-87b88c0.json` (15 arms, to 300,000 keys, 5 reps).
- Gate (`measure/logs/quick-ids-gate.txt`): class `.../hypervisor/kids`, 0 prior rows:
  `no band yet: fewer than 3 prior rows for every quantity (2288 quantities)`;
  `ok: nothing worse than the window (0 flagged)`.
- C0 has no quick row of ids on any class, so there is no (b) or (c).
- (a) comparators ahead, every rep apart, 60 cells (`measure/cmp/quick-ids.txt`):
  the same 48 as the numbered row (bytes on disk, device bytes, the
  recovery opens, both groups, every rung), and FASTER over the held arm
  in 12 mixes: `ycsb-B`, `-F` at 10,000 (1.31x, 1.65x); `ycsbs-A`, `-B`,
  `-D`, `-F` at 10,000 (1.75x, 2.38x, 1.32x, 1.77x); `ycsbs-A` at 30,000
  (1.84x); `ycsbs-A`, `-B`, `-C`, `-D` at 100,000 (2.14x, 2.27x, 1.98x,
  2.31x); `ycsbs-D` at 300,000 (1.19x). No rate cell of LMDB's or RocksDB's.

## 3. Encrypted roster, quick row

- Build: `sh scripts/deps.sh openssl` (`all deps ready: openssl`), then
  `cd bench && cargo build --release --no-default-features --features enc --target-dir target-enc --bin bench`
  (cargo reported 7m 31s); stamp `87b88c05…`, clean.
- Command: `cd /home/user/m87/bench && TMPDIR=/home/user/base/tmp/enc-quick ./target-enc/release/bench run --scale quick --arms enc --out /home/user/base/rows-enc`
- Start 2026-11-30T15:11:25Z, row written by 15:42:22Z (31 minutes), exit 0. No kill.
  One `read-cold` pass took its second attempt; none refused. The commit and
  push of section 2 were made in this run's first four seconds.
- Row: `measure/rows-enc/quick/20261130T151125Z-87b88c0.json` (12 arms, to 300,000 keys, 5 reps).
- The row has no gate (it is no part of the standing series). Read:
  `python3 scripts/encrow.py <row>` → `measure/logs/encrow.txt`:
  - supdb-cipher against lmdb3-enc: ahead 123, behind 17, unresolved 8
  - supdb-cipher against rocksdb-tuned-enc: ahead 116, behind 9, unresolved 23
  - supdb-ingestcipher against lmdb3-nosync-enc: ahead 123, behind 17, unresolved 16
  - supdb-ingestcipher against rocksdb-tuned-nosync-enc: ahead 127, behind 9, unresolved 20
  - supdb-cipher against supdb: ahead 1, behind 42, unresolved 105;
    supdb-ingestcipher against supdb-ingest: ahead 2, behind 46, unresolved 108
- (a) where the encrypted comparators lead (the reader's BEHIND cells):
  bytes on disk and device bytes a byte stored at every rung (0.40-0.54x),
  the recovery opens against LMDB at every rung, and four load rates:
  `supdb-cipher` at 10,000 against lmdb3-enc (0.72x) and at 300,000
  against rocksdb-tuned-enc (0.72x); `supdb-ingestcipher` at 100,000
  against lmdb3-nosync-enc (0.67x) and at 30,000 against
  rocksdb-tuned-nosync-enc (0.77x).
- C0's encrypted row is of the 2.10GHz class
  (`release-measure:measure/rows-enc/quick/20261127T234108Z-b3a043d.json`),
  so no cell is compared with it. Its reading, for the record and not as a
  verdict: 111/17/16, 114/9/21, 118/19/15, 119/8/25, 0/43/101, 2/35/115.

## 4. Bounded row, 1.25 GiB, numbered keys — cut by a container restart, not resumed

- Command: `cd /home/user/m87/bench && TMPDIR=/home/user/base/tmp/ooc-1280-num sh scripts/ooc.sh 1342177280 --out /home/user/base/rows`
- Start 2026-11-30T15:42:48Z. The container was restarted between 18:31Z
  and 18:42Z (uptime 0 at 18:42:51Z), in rep 3 of the 10M rung: the run's
  last line is at 9,795 s (18:26Z), with LMDB's pass in flight. Not a kill
  under the bound; no pass was killed before it. Until 18:31Z the session
  held the run by foreground waits; at 18:31Z it ended its turn with a
  ten-minute wake-up scheduled, so that the coordinator's messages could
  reach it, and the restart came inside that wait.
- The container came back on another host class:
  `x86_64/intel-r-xeon-r-processor-2.80ghz/4c/16g/hypervisor` (kernel
  6.18.44-fc-v1045). Every row above is of the 2.30GHz class; the baseline
  has no row of the 2.80GHz class. A resume on another class is refused,
  so none was attempted.
- What stands: the 3M rung whole, 3 reps (the partial row as the run last
  wrote it, `measure/rows/ooc-cut/20261130T154252Z-87b88c0.json`, 1507
  measurements; not a row of the series), and in the ledger reps 1 and 2
  of the 10M rung (`measure/rows/inflight/20261130T154252Z-87b88c0`;
  resume with `sh scripts/ooc.sh 1342177280 --resume <ledger>` on a 2.30GHz
  host with the same binary). The run's stdout to the cut:
  `measure/logs/ooc-1280-num-cut.out`.
- `/home/user/base` and `/home/user/m87` survived the restart; the binary's
  stamp still reads `87b88c05`, clean.

## 5. C0's binaries on this container

- On the coordinator's word (the fix of the recovery open is an engine
  commit, so the list starts again at it; C0's rows are wanted on this host
  for the cells with no same-class C0 row, which on the 2.80GHz class is
  every cell).
- Detached worktree of `b3a043dc` at `/home/user/c0`, clean;
  `sh scripts/deps.sh`: `all deps ready: rust node libclang faster` (PIN = COMMIT = 332ea7da).
- `cargo build --release --bin bench` (cargo reported 9m 42s): stamp
  `b3a043dcad52f64b69af6590cafbeb94beb55d98`, no `-dirty`.
- `cargo build --release --no-default-features --features enc --target-dir target-enc --bin bench`
  (in two calls, the first stopped by this session's own ten-minute limit
  at the last crate): stamp `b3a043dc…`, clean.
- Both built with no run in flight, 2026-11-30T18:44Z to 19:04Z.

# Second list: `3001060f` against C0, pairs of one boot

The coordinator stopped the list at `87b88c05` after section 4: the
recovery family section 1 flagged was confirmed there by an alternated
pairing as the engine's, and fixed in `3001060f` ("An open reads its paged
log once, where it lies"). The rows of record are taken at `3001060f`
(detached worktree `/home/user/h30`, stamp `3001060f80674cc9c4901108d9ab6602524ba77c`,
clean; cargo reported 8m 58s). The container was restarted again while the
session's turn was ended with nothing running (uptime 0 at 2026-11-30T19:29Z)
and came back as `x86_64/intel-r-xeon-r-processor-2.10ghz/4c/16g/hypervisor`:
three classes in a day, one per idle restart. From here each kind of row is
a pair taken in one boot with the session's turn held open across both, the
head's row and C0's (`/home/user/c0`), and lists (b) and (c) are read from
the pair alone. The floor beside a cell is the baseline's of the 2.30GHz
class (`release-measure:measure/pairs`), since none was taken on 2.10GHz.
A pair is one reading, not a verdict.

Boot of 2026-11-30T19:29Z, 2.10GHz class (checked before each run: same class, uptime rising).

## 6. Pair 1: quick, numbered keys

- C0 first: `cd /home/user/c0 && sh scripts/check.sh quick`, 19:29:35Z to
  19:52:10Z, `all checks passed: quick`; gate `host: OUT OF BAND` (mem-floor
  5.36M against the window's 6.18-7.72M; wal-floor 0.88M against 1.18-1.77M),
  9 of 2228 no verdict, nothing the engine's own, 37 flagged
  (`measure/logs/c0-quick-num-gate.txt`). Row `measure/c0-here/quick/20261130T192942Z-b3a043d.json`.
- Head: `cd /home/user/h30 && sh scripts/check.sh quick`, 20:55:41Z to
  21:22:56Z (27 minutes), exit 1 at its gate, no kill. Row
  `measure/rows-3001060/quick/20261130T205541Z-3001060.json`.
  Gate (`measure/logs/h30-quick-num-gate.txt`), 10 prior rows of the class:
  `host: OUT OF BAND` (mem-floor 5.40M, wal-floor 1.02M, as C0's row an hour before);
  `REGRESSED: 40 of 2288 quantities are worse than every row in the window; 4 withheld from the machine`.
  The 40 named: the load's `device_bytes_per_byte` on the supdb arms and
  comparators (the stepped quantity), the two floors, and FASTER's
  `threads-RMW` on one thread at 100,000 (a comparator). The 4 withheld:
  `supdb-heldnoframes` `recover-shuffled open_ms` at 30,000 to 300,000
  (1.4-1.9 ms against the window's 0.5-1.2) and its `threads-RMW-uniform` on three threads at 300,000.
- The pair (`measure/cmp/pair1-quick-num.txt`). Floors, head over C0: mem 1.01x,
  page 0.95x, scan 0.93x, wal 1.16x. Comparators' rate cells: median 1.02x,
  tenth to ninetieth percentile 0.88x to 1.16x; 7 of 456 with every rep apart.
  - The cells the fix is for, `supdb` at 300,000 keys by rep, ms:
    `recover-shuffled open_ms` head 110 111 139 111 120, C0 here 123 138 117 116 110
    (the baseline's row of this class: 113 134 110 126 114);
    `recover open_ms` head 68.3 74.9 69 73.5 74.5, C0 here 79.2 74.5 72.7 67.9 70.7.
    Both level, at 100,000 too, and for `supdb-ingest`; RocksDB level.
  - (a) comparators ahead, every rep apart, 58 cells: the 48 of bytes on
    disk, device bytes and the recovery opens, and FASTER over the held arm
    in 10 mixes (`ycsb-F` at 10,000, 100,000 and 300,000: 1.68x, 1.56x,
    1.43x; `ycsbs-A`, `-B`, `-F` at 10,000: 1.76x, 2.55x, 1.32x; `ycsbs-A`,
    `-B` at 30,000: 1.75x, 1.32x; `ycsbs-F` at 100,000 and 300,000: 1.40x, 1.13x).
    No rate cell of LMDB's or RocksDB's.
  - (b) worse, 2 single cells (`supdb-forms` burst at 1% at 10,000, 0.80x;
    `supdb-ingest` `recover-shuffled first_read_us` at 30,000, 1.31x): no family.
  - (c) better, 20 cells, one family: `recover first_read_us`, the first
    read after the open of an ordered load, 0.11-0.27x C0's at 100,000 and
    300,000 on every durable arm and the held arm (9-12 µs against 44-99),
    comparators level (13 cells). The rest single cells.
  - Stepped and not compared: the mixes (712), device bytes (60); `read-cold` new (60).

## 7. Pair 2: quick, ids

- C0 first: `cd /home/user/c0 && KEYS=ids sh scripts/check.sh quick`, 19:52:22Z to
  20:16:04Z, `all checks passed: quick`. Row `measure/c0-here/quick/20261130T195222Z-b3a043d.json`.
- Head: `cd /home/user/h30 && KEYS=ids sh scripts/check.sh quick`, 21:23:38Z to
  21:51:19Z (28 minutes), exit 0, `all checks passed: quick`, no kill. Row
  `measure/rows-3001060/quick/20261130T212338Z-3001060.json`. Gate
  (`measure/logs/h30-quick-ids-gate.txt`): class `.../kids`, 1 prior row,
  `no band yet: fewer than 3 prior rows for every quantity (2288 quantities)`.
- The pair (`measure/cmp/pair2-quick-ids.txt`, floor `floor-supdb-core-ids`).
  Floors, head over C0: mem 0.96x, page 1.05x, scan 1.01x, wal 0.83x.
  Comparators' rate cells: median 1.02x, tenth to ninetieth percentile
  0.84x to 1.16x; 16 of 456 with every rep apart.
  - (a) comparators ahead, every rep apart, 55 cells: the 48 of bytes on
    disk, device bytes and the recovery opens; LMDB without sync over
    `supdb-ingest` in `ycsbs-E` at 10,000 and 30,000 (1.33x, 1.14x); FASTER
    over the held arm in the burst at 1% at 10,000 (1.32x),
    `threads-A-uniform` on one thread at 100,000 (1.30x), and `ycsb-F`,
    `ycsbs-D`, `ycsbs-F` at 300,000 (1.24x, 1.21x, 1.14x).
  - (b) worse: none.
  - (c) better, 35 cells (6 withheld on a comparator). Families:
    `recover first_read_us` 0.03-0.18x C0's at 100,000 and 300,000 on every
    durable arm (5-10 µs against 55-201), comparators level, as in pair 1;
    `recover open_ms` at 300,000 0.64-0.79x on four arms (68-71 ms against
    89-107); the shuffled load at 300,000 1.14-1.21x on six arms, where
    FASTER's reads 1.42x with reps overlapping, so the rung leaned.

## 8. Pair 3: the encrypted roster's quick row

- C0 first: `cd /home/user/c0/bench && ./target-enc/release/bench run --scale quick --arms enc --out /home/user/base/c0rows-enc`,
  20:16:13Z to 20:46:21Z, exit 0. Row `measure/c0-here/enc-quick/20261130T201614Z-b3a043d.json`;
  `encrow.py`: `measure/logs/c0-here-encrow.txt` (120/16/8, 116/11/17, 120/18/…, 124/9/…).
- Head: the same from `/home/user/h30/bench` (enc build: cargo reported 8m 18s,
  stamp `3001060f…`, clean), 22:00:04Z to 22:32:34Z (32 minutes), exit 0, no kill.
  Row `measure/rows-3001060/enc-quick/20261130T220004Z-3001060.json`.
  `encrow.py` (`measure/logs/h30-encrow.txt`): supdb-cipher against lmdb3-enc
  ahead 126, behind 17, unresolved 5; against rocksdb-tuned-enc 123/9/16;
  supdb-ingestcipher against lmdb3-nosync-enc ahead 125, behind 17;
  against rocksdb-tuned-nosync-enc ahead 130, behind 10.
- (a) where the encrypted comparators lead, every rep apart: bytes on disk
  and device bytes at every rung, the recovery opens against LMDB, and load
  rates: `supdb-cipher` at 10,000 and 30,000 against lmdb3-enc (0.68x,
  0.71x), at 10,000 against rocksdb-tuned-enc (0.62x); `supdb-ingestcipher`
  at 10,000 against lmdb3-nosync-enc (0.62x), at 10,000 and 100,000 against
  rocksdb-tuned-nosync-enc (0.68x, 0.75x).
- The pair (`measure/cmp/pair3-enc-quick.txt`). Floors, head over C0: mem 0.97x,
  page 1.09x, scan 1.02x, wal 1.18x. Comparators' rate cells: median 1.07x,
  tenth to ninetieth percentile 0.98x to 1.26x: the head's sitting leaned faster.
  - (b) worse. `supdb-ingestcipher`'s recovery opens: `recover open_ms` at
    300,000 head 158 160 168 169 161 against C0 here 125 123 137 138 122
    (the baseline's row 127 142 108 116 117); `recover-shuffled` at 100,000
    50.9 50.5 49.5 61.5 49.2 against 44.2 33.9 36.9 34.2 39.8. Taken to an
    alternated pairing before being called the engine's, below. And bytes
    on disk a byte stored of both cipher arms, 0.1-0.2% up at every rung
    (2.489 against 2.486 at 10,000; a count, the same in every rep).
  - (c) better: 13 cells, single arms and rungs (threaded reads on two
    threads 1.36-1.44x in four cells), beside comparators leaning the same way.
- The alternated pairing, same boot, 22:33:11Z to 22:34:30Z: the two enc
  binaries by turns, H C C H H C, each
  `./target-enc/release/bench ab --arms supdb-ingestcipher,rocksdb-tuned-nosync-enc --size 300000 --passes recover --reps 3 --pairs open_ms`
  (`measure/tools/altpair.sh`; tables `measure/pairs2/encopen-300k-*`).
  `supdb-ingestcipher` medians, ms, in run order:
  `recover open_ms` H 156.8, C 117.9, C 125.3, H 160.1, H 161.3, C 117.7;
  `recover-shuffled open_ms` H 157.5, C 127.1, C 111.6, H 148.3, H 156.0, C 115.8.
  By rep the head reads 147-202 and C0 106-137, no overlap in either cell.
  The control, RocksDB encrypted without sync: `recover` 205.9, 207.2, 206.4,
  205.4, 206.9, 202.8; `recover-shuffled` 733, 702, 758, 726, 813, 742: level.
  So the open of a buffered store under a cipher is about 1.3x C0's at
  `3001060f` in one sitting of six alternated runs. The rows put it at
  `87b88c05` already (the arm's open over `supdb-cipher`'s in one row:
  0.61-0.79 in C0's row here, 0.77-0.97 at `87b88c05`, 0.90-1.05 at `3001060f`).
  `supdb-cipher`'s own opens read level with C0's in the pair.

## 9. Bounded row, 1.25 GiB, numbered, at `3001060f` — stopped on the coordinator's word

- Started 2026-11-30T22:35:03Z (`sh scripts/ooc.sh 1342177280 --out /home/user/base/h30rows`),
  stopped by hand (SIGTERM) at 22:45Z in rep 2 of the 3M rung: another
  engine commit is coming, so `3001060f` will not be the commit of record
  and a three-hour row of it would be retaken. Not a kill under the bound.
  Its ledger, partial output and stores were removed; the run's group was removed by `ooc.sh`.
- The head halves of pairs 1 to 3 stay as rows of `3001060f`: they are the reading of the recovery fix.

## 10. C0's bounded row, 1.25 GiB, numbered (pair 4's C0 half) — cut by a restart, the boot lost

- `cd /home/user/c0/bench && sh scripts/ooc.sh 1342177280 --out /home/user/base/c0rows`,
  start 2026-11-30T22:45:52Z, on the 2.10GHz boot of 19:29Z. The session's
  worker and the container were restarted at about 2026-12-01T00:15Z to
  00:17Z (the run's last write 00:14:48Z; uptime 0 at 00:17:28Z), while the
  session was inside a foreground wait with its turn open: holding the turn
  did not keep this boot past 4 h 47 m. In rep 2 of the 10M rung; not a kill
  under the bound, no pass killed.
- The container came back as `x86_64/intel-r-xeon-r-processor-2.30ghz/4c/16g/hypervisor`.
- Kept: the 3M rung whole and rep 1 of 10M, ledger
  `measure/c0-here/inflight/20261130T224600Z-b3a043d` and the partial row
  under `measure/c0-here/ooc-cut/` (2.10GHz class; not resumable here).
- The boot that held C0's halves of pairs 1 to 3 is gone, so a head row
  taken from here is not of their boot.

# Third list: `4485d54e`, the commit of record

`4485d54e` ("An open under a cipher reads its log where it lies; the fuzz's
form builder keeps its class") is the commit the rows of record are taken
at; nothing taken at `3001060f` is one. Detached worktree `/home/user/h44`,
clean; default build (cargo reported 6m 40s) and enc build (6m 12s), both
stamps `4485d54ead8624de2550ce7941666a1994dd4750`. The coordinator's plan from
here, fitted to boots that last under five hours: the quick rows as pairs
of one boot (head, then C0); the long rows' comparison with the freeze by
alternated `bench ab` sittings of the two binaries; the head's long rows
taken whole, alone, for the series.

Boot of 2026-12-01T00:17Z, `x86_64/intel-r-xeon-r-processor-2.30ghz/4c/16g/hypervisor`.

## 11. C0's bounded row, 1.25 GiB, numbered, second attempt — stopped on the coordinator's word

- Start 2026-12-01T00:18:12Z on this boot, stopped by hand at 01:17Z in
  rep 2 of the 10M rung: a lone C0 bounded row has no head row to be read
  against unless a boot lasts seven hours. Not a kill under the bound. The
  3M rung as it stood: `measure/c0-here/ooc-stopped/20261201T001820Z-b3a043d.json` (a record, not a row).

## 12. The buffered cipher arm's open, C0 against `4485d54e`, alternated

- 01:30:56Z to 01:31Z, the two enc binaries C H H C C H H C, each
  `./target-enc/release/bench ab --arms supdb-ingestcipher,supdb-ingest --size 300000 --passes recover --reps 3 --pairs open_ms`
  (`measure/tools/altpair2.sh`; tables `measure/pairs2/encopen44-300k-*`).
- `supdb-ingestcipher` medians, ms, in run order:
  `recover open_ms` C 81.9, H 77.8, H 80.2, C 103.5, C 79.6, H 77.9, H 80.2, C 101.9;
  `recover-shuffled open_ms` C 79.4, H 79.2, H 75.9, C 78.5, C 76.2, H 76.8, H 75.3, C 76.1.
  The head's four runs read 77.8-80.2 and 75.3-79.2; C0's 79.6-103.5 (two
  shapes, about 80 and about 102) and 76.1-79.4. Level: the 1.3x of
  section 8 is gone at `4485d54e`.
- The plain arm beside it (`supdb-ingest`, the same code path without the
  cipher): `recover` 44.5-57.0 at C0, 46.3-48.7 at the head.

## 13. Quick numbered at `4485d54e`, first attempt — cut by a restart

- Start 2026-12-01T01:31:58Z on the 2.30GHz boot; the worker and container
  were restarted at 01:37Z (the run's last write 01:37:06Z; uptime 0 at
  01:37:29Z) inside a foreground wait, 5 minutes in, at the 100,000 rung's
  warmup. That boot lasted 1 h 20 m. Nothing kept (the quick group clears
  its ledger at its next run).
- The container came back as `x86_64/intel-r-xeon-r-processor-2.10ghz/4c/16g/hypervisor`.

Boot of 2026-12-01T01:37Z, 2.10GHz class.

## 14. Record pair 1: quick, numbered keys, `4485d54e` and C0

- Head first: `cd /home/user/h44 && sh scripts/check.sh quick`, 01:37:42Z to
  02:02:21Z (25 minutes), exit 1 at its gate, no kill. Row
  `measure/rows-4485d54/quick/20261201T013747Z-4485d54.json`. Gate
  (`measure/logs/h44-quick-num-gate.txt`), 10 prior rows of the 2.10GHz class:
  `host: floors within the window (4 of 4), 2 above it`;
  `REGRESSED: 43 of 2288 quantities are worse than every row in the window`:
  the load's `device_bytes_per_byte` in 40 cells (the stepped quantity,
  comparators among them) and `supdb-heldnoframes` `recover-shuffled open_ms`
  at 30,000, 100,000 and 300,000 (1.3-1.8 ms against the window's 0.5-1.2).
- C0: `cd /home/user/c0 && sh scripts/check.sh quick`, 02:02:32Z to 02:22:43Z,
  exit 1 at its gate: `REGRESSED: 3 of 2228`, the same three cells of
  `supdb-heldnoframes` (1.4-2.4 ms). So that open reads out of the window
  at the freeze too on this boot: the host's, not the head's. Row
  `measure/c0-boot3/quick/20261201T020233Z-b3a043d.json`, gate `measure/logs/c0-boot3-quick-num-gate.txt`.
- The pair (`measure/cmp/rec-pair1-quick-num.txt`; floor of the 2.30GHz class).
  The two sittings were not the same machine: floors, head over C0, mem
  1.79x, scan 1.17x, wal 1.14x, page 1.00x; comparators' rate cells median
  1.07x, tenth to ninetieth percentile 0.96x to 1.34x, 35 of 456 with every
  rep apart, 21 of them faster in the head's sitting.
  - The cells the fixes are for, `supdb` at 300,000 by rep, ms:
    `recover-shuffled open_ms` head 113 107 99.7 115 102, C0 126 107 103 110 104;
    `recover open_ms` head 71.7 66.8 64 84.9 82.1, C0 66.7 68.4 68.5 87.5 68.5. Level.
  - `recover first_read_us`, `supdb` at 300,000: head 13 9.75 9.1 21.7 12.8,
    C0 10.2 10.1 10.5 21.2 10.7 µs: level. The 0.1-0.27x of section 6 does
    not repeat: there C0's row read 44-99 µs, here 10. That was C0's sitting
    on that boot and not the head.
  - (a) comparators ahead, every rep apart, 68 cells: the 48 of bytes on
    disk, device bytes and the recovery opens; FASTER over the held arm in
    20: `read-cold` at 10,000 (1.20x); `ycsb-F` at 10,000, 30,000, 100,000
    (1.59x, 1.54x, 1.47x); `ycsb-A` at 30,000 and 100,000 (1.28x, 1.25x);
    `ycsb-B` at 30,000 (1.21x); `ycsbs-A`, `-B`, `-C`, `-D`, `-F` at 10,000
    (1.28x, 1.84x, 1.17x, 1.25x, 1.49x); `ycsbs-A`, `-B`, `-D`, `-F` at
    30,000 (1.87x, 1.45x, 1.57x, 1.55x); `ycsbs-D`, `-F` at 100,000 (1.33x,
    1.38x) and at 300,000 (1.13x, 1.17x). No rate cell of LMDB's or RocksDB's.
  - (b) worse: none that stands (one cell, withheld on its comparator).
  - (c) better: 71 cells past the floor with reps apart, 29 withheld on a
    comparator; almost all at 10,000 and 30,000, the rungs the head ran
    while the machine read faster. No family is read as the engine's from
    this pair.

## 15. Record pair 2: quick, ids, `4485d54e` and C0

- Head first: `cd /home/user/h44 && KEYS=ids sh scripts/check.sh quick`, 02:23:20Z to
  02:50:02Z (27 minutes), exit 0, `all checks passed: quick`, no kill. Row
  `measure/rows-4485d54/quick/20261201T022320Z-4485d54.json`. Gate
  (`measure/logs/h44-quick-ids-gate.txt`): class `.../kids`, 1 prior row,
  `no band yet: fewer than 3 prior rows for every quantity (2288 quantities)`.
- C0: the same from `/home/user/c0`, 02:50:11Z to 03:12:15Z, `all checks passed: quick`.
  Row `measure/c0-boot3/quick/20261201T025011Z-b3a043d.json`.
- The pair (`measure/cmp/rec-pair2-quick-ids.txt`, floor `floor-supdb-core-ids`
  of the 2.30GHz class). One machine across the two sittings: floors, head
  over C0, mem 0.96x, page 1.01x, scan 0.96x, wal 0.91x; comparators' rate
  cells median 1.00x, tenth to ninetieth percentile 0.87x to 1.19x, 4 of 456 with every rep apart.
  - (a) comparators ahead, every rep apart, 54 cells: the 48 of bytes on
    disk, device bytes and the recovery opens; LMDB without sync over
    `supdb-ingest` in `ycsbs-E` at 10,000 (1.32x; a roadmap target, the
    coordinator's pairing); FASTER over the held arm in `ycsbs-B` at 10,000
    (1.31x), `ycsb-F` at 100,000 (1.22x), and `read-cold`, `ycsbs-D`,
    `ycsbs-F` at 300,000 (1.10x, 1.25x, 1.23x).
  - (b) worse: none.
  - (c) better: 5 single cells (threaded scans at 300,000 on three arms,
    1.16-1.25x; one `recover first_read_us`): no family.

## 16. Record pair 3: the encrypted roster's quick row, `4485d54e` and C0

- Head first: `cd /home/user/h44/bench && ./target-enc/release/bench run --scale quick --arms enc --out /home/user/base/h44rows-enc`,
  03:12:35Z to 03:45:38Z (33 minutes), exit 0, no kill. Row
  `measure/rows-4485d54/enc-quick/20261201T031236Z-4485d54.json`.
- C0: the same from `/home/user/c0/bench`, 03:45:46Z to 04:12Z, exit 0. Row under `measure/c0-boot3/enc-quick/`.
- `encrow.py` at the head (`measure/logs/h44-encrow.txt`): supdb-cipher against
  lmdb3-enc ahead 118, behind 18, unresolved 12; against rocksdb-tuned-enc
  117/9/22; supdb-ingestcipher against lmdb3-nosync-enc 120/18/18; against
  rocksdb-tuned-nosync-enc 129/10. C0's row of this boot
  (`measure/logs/c0-boot3-encrow.txt`): 119/16/9, 118/9/17, 117/17/18, 117/8.
- (a) where the encrypted comparators lead, every rep apart: bytes on disk
  and device bytes at every rung, the recovery opens against LMDB, and load
  rates: `supdb-cipher` at 10,000 and 100,000 against lmdb3-enc (0.72x,
  0.87x) and at 10,000 against rocksdb-tuned-enc (0.66x);
  `supdb-ingestcipher` at 10,000 and 100,000 against lmdb3-nosync-enc
  (0.72x, 0.82x) and against rocksdb-tuned-nosync-enc (0.67x, 0.79x).
- The pair (`measure/cmp/rec-pair3-enc-quick.txt`). Floors, head over C0: mem
  0.92x, page 0.93x, scan 1.19x, wal 0.89x; comparators' rate cells median
  0.95x, tenth to ninetieth percentile 0.83x to 1.07x; 14 of 736 with every rep apart.
  - (b) worse: bytes on disk a byte stored of both cipher arms, 0.1-0.2% up
    at every rung (2.489 against 2.486 at 10,000; 2.469 against 2.465 at
    300,000), a count, the same in every rep, 8 cells. No rate and no open:
    the buffered cipher arm's recovery opens of section 8 are not in the list.
  - (c) better: 4 single cells; no family.

## 17. The bounded comparison with the freeze, by alternated sittings

`measure/tools/bsit.sh BOUND SIZE KEYS`: each sitting is `pair.sh`'s (room
above the bound first, the SUPDB_ variables scrubbed)
`bench ab --arms supdb,lmdb-nordahead --size SIZE --bound BOUND --ops-div 10 --reps 3 --keys KEYS --passes load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag --pairs ' '`,
with the head's binary (H, `4485d54e`) and C0's (C) by turns and the arms'
order turned between a binary's two sittings: H supdb first, C supdb first,
C LMDB first, H LMDB first. LMDB is each sitting's control. Tables
`measure/bsit/<name>-{H1,C1,C2,H2}.{out,err}`; read by
`measure/tools/bsit_read.py` into `measure/cmp/bsit-<name>.txt`: a cell is
listed where both of the head's medians lie on one side of both of C0's.

- **1.25 GiB, 3M, numbered** (`b1280m-numbered-3000000`), 2.10GHz boot of
  01:37Z: H1 04:13:36Z-04:27:03Z, C1 -04:41:54Z, C2 -04:53:23Z, H2 -05:04:53Z,
  every sitting exit 0, no kill. A sitting takes 11 to 15 minutes.
  supdb, head over C0: nothing worse. `scan entries_per_s` on one thread
  1.28x (3.44e7 and 4.01e7 against 2.87e7 and 2.97e7; LMDB 1.00x), the one
  timed cell with the head's sittings apart from C0's. One head sitting
  read the scans at the sweep's first point at 1.06e7 where the other three
  sittings read 3.7-3.8e7: two shapes, not resolved. Reads, threaded reads
  and scans, both loads, bursts: within 0.94-1.07x with sittings overlapping.
  Stepped and not compared: the mixes; the load's device bytes (LMDB's own
  reads 1.40 at the head against 2.47 at C0, the counter's definition).
- **1.25 GiB, 3M, ids** (`b1280m-ids-3000000`): 05:05:40Z to 05:54Z.
  **1 GiB, 3M, numbered** (`b1024m-numbered-3000000`): 05:54:51Z to 06:44Z.
  **1 GiB, 3M, ids** (`b1024m-ids-3000000`): 06:44:33Z to 07:38Z. Same boot;
  all twelve sittings exit 0, no kill. Readings in `measure/cmp/bsit-<name>.txt`.
- Across the four sets at 3M, supdb, head over C0:
  - Worse, timed: nothing that holds. Single cells with the control apart
    the same way or the head's two sittings barely apart (the ordered load
    0.88x under 1.25 GiB with ids, LMDB 0.89x; lag scans at 10% under 1 GiB
    with ids 0.84x).
  - Worse, a count, in all four sets: the operating thread's device bytes
    read an operation (`read_bytes_per_op`) in the shuffled load, 0.049-0.055
    at the head against 0.012 at C0, and in the bursts at 100%, 0.073-0.080
    against 0.017-0.024, and at 10%, 0.061 against 0. About four times, and
    small: 0.05 bytes an operation is some 160 KB over a load of 3M keys.
  - Better, timed: `scan entries_per_s` on one thread 1.21-1.28x in three
    sets of four (LMDB 0.96-1.02x), 0.92x with sittings overlapping in the
    fourth (1 GiB numbered); the sweep's first-point scans 1.22-1.26x in
    the two sets of ids (LMDB 0.99-1.08x).
  - Stepped and not compared: the mixes, the load's device bytes.
- **1 GiB, 10M, numbered** (`b1024m-numbered-10000000`), two sittings on the
  coordinator's word, supdb first in both: H1 07:48:53Z to 09:14:40Z (86
  minutes), C1 09:14:40Z to 10:34:08Z (79 minutes), both exit 0, no kill,
  same 2.10GHz boot. (A first H1 under 1.25 GiB was stopped ten minutes in
  on the coordinator's word, under 1 GiB being the cell clearly out of
  core; its output was removed.) Read rep by rep by
  `measure/tools/bsit_pair.py` into `measure/cmp/bsit-b1024m-numbered-10000000.txt`.
  A pair of one order resolves a factor and nothing under it.
  - The control leaned: LMDB's cells read 0.77-0.97x in the head's sitting,
    most near 0.93x, six with every rep apart.
  - supdb, head over C0, every rep apart: the ordered load 0.83x (LMDB
    0.77x, reps overlapping); the shuffled load 0.91x (LMDB 0.97x); the
    bursts at 10% 0.75x and at 100% 0.87x (LMDB 0.94x in both, reps apart);
    scans on two threads 0.94x (LMDB 0.94x). The burst at 1% 0.68x with
    reps overlapping (LMDB 0.88x).
  - One family reads beyond the control: the sweep's bursts, 0.68-0.87x
    against LMDB's 0.88-0.94x. Their counts on the writer's thread:
    `read_bytes_per_op` 0.041, 0.036, 0.028 at 1, 10, 100% at the head
    against 0.082, 0, 0.0096 at C0 (the shuffled load 0.053 against 0.019),
    the rotation's read the coordinator named and fixed in `5488cd3c`.
  - No factor: nothing of supdb's reads beyond 0.68x or 1.16x but one cell
    of two shapes (lag scans at 10%: C0's reps 2.41e6, 1.04e6, 1.16e6 against the head's 2.2-2.7e6).
- **The same cell at `5488cd3c`** (F1: one sitting, supdb first, 10:43:41Z
  to 12:03:06Z, 79 minutes, exit 0, same boot; `5488cd3c` built in a
  detached worktree `/home/user/h54`, cargo reported 8m 10s, stamp clean),
  read against C1 and H1 by rep in `measure/cmp/bsit-b1024m-numbered-10000000-F1.txt`:
  - The bursts read with C0's: `updates_per_s` at 1% 1.04e6 1.24e6 1.36e6
    against C1's 1.14e6 1.30e6 1.28e6 (0.97x); at 10% 8.4-9.2e5 against
    8.1e5-1.0e6 (0.98x); at 100% 3.95-4.05e5 against 3.87-4.04e5 (1.03x).
    LMDB's in the same sittings 0.93x, 0.99x, 1.00x. The 0.68-0.87x of H1
    does not repeat.
  - H1 was the slower sitting throughout: against C1, LMDB's cells read
    0.77-0.97x in H1 and 1.00-1.11x in F1; supdb's 0.73-0.94x in H1 and 0.97-1.12x in F1.
  - The count: `read_bytes_per_op` on the writer's thread in the shuffled
    load 0.02 0.02 0.01 at `5488cd3c` against C0's 0.03 0.02 0.01 and
    `4485d54e`'s 0.06 0.05 0.05; in the burst at 100% 0.01 against 0.01
    and 0.03. Back at C0's.
  - supdb at `5488cd3c` over C0 with every rep apart, unstepped: lag scans
    at 1% 1.03x, scan-mixed on two and three threads 1.05x and 1.06x
    (LMDB 1.03x in all three, reps apart too). Nothing worse.
- **1.25 GiB, 3M, numbered at `5488cd3c`** (`f-b1280m-numbered-3000000`,
  `measure/tools/bsit54.sh`): H1 12:03:46Z, C1 12:13:48Z, C2, H2 12:32:46Z to
  12:42:15Z, every sitting exit 0, no kill, same boot. Reading
  `measure/cmp/bsit-f-b1280m-numbered-3000000.txt`.
  - The count, `read_bytes_per_op` on the writer's thread, head | C0, both
    sittings alike: shuffled load 0.0123-0.0137 | 0.0123; burst at 100%
    0.0182 | 0.0182; at 10% 0.0152 | 0; at 1% 0 | 0.1365. The shuffled load
    and the full burst are at C0's; the one read a rotation falls in the
    10% burst at the head and in the 1% burst at C0.
  - Timed, head over C0, both head sittings on one side of both of C0's:
    all under a tenth but one (shuffled load 0.95x, LMDB 1.01x; threaded
    reads on three threads 0.89x, LMDB 0.99x; threaded scans on three 0.92x,
    LMDB 0.98x; burst at 100% 0.95x, LMDB 1.00x; ordered load 1.03x;
    scan-mixed on three 1.06x). The one past a tenth: lag scans at 100%
    0.81x (LMDB 0.99x). Scans on one thread 0.99x: the 1.21-1.28x of the
    sets at `4485d54e` does not repeat here.
- **The first-point lag scans by rep**, every 3M sitting
  (`measure/cmp/bsit-first-point-by-rep.txt`): of 60 reps of supdb's, three
  read under half their sitting's best: two in `b1280m-numbered-3000000-H2`
  (`4485d54e`: 3.95e7, 1.06e7, 1.05e7) and one in the same set's C2 (C0:
  3.88e7, 9.01e6, 3.83e7). The shape is at the freeze too.

# Rows of record at `5488cd3c`, the head alone

`5488cd3c` ("A rotation reads one page of the spare it takes, and none
ahead") is the last commit that touches code; the long rows are taken at
it, alone, for the series. Detached worktree `/home/user/h54`, stamp
`5488cd3c5cc083b185796451182524a396cafd40`, clean. Same boot as the sittings
above (2.10GHz, up since 2026-12-01T01:37Z).

## 18. Bounded row, 1.25 GiB, numbered keys, `5488cd3c`

- Command: `cd /home/user/h54/bench && TMPDIR=/home/user/base/tmp/h54-ooc-1280-num sh scripts/ooc.sh 1342177280 --out /home/user/base/h54rows`
- Start 2026-12-01T12:42:50Z, verdict `ooc.sh: bounded run under 1342177280 bytes banked`
  at 15:49:30Z (3 h 07 m), one sitting, no kill.
- Row: `measure/rows-5488cd3/ooc/20261201T124253Z-5488cd3.json` (10 arms, rungs 3M and 10M, 3 reps).
- Gate `bench gate <row> --runs runs` (exit 1; `measure/logs/h54-ooc-1280-num-gate.txt`),
  10 prior rows of class `.../b1280m`, floors within the window (8 of 8):
  `REGRESSED: 18 of 3074 quantities are worse than every row in the window`;
  no band yet for 520; 108 flagged better. The 18: the load's
  `device_bytes_per_byte` on supdb arms and RocksDB (the stepped quantity);
  `lag-burst read_bytes_per_op` at 10% at 3M on four supdb arms, 0.02 B/op
  against a window of 0 (the one rotation's read, which falls in that burst
  at this commit and in the 1% burst at C0, section 17); a comparator's
  `read_us_per_io`; and cells of `supdb-nozpages`, the raw form alone, at
  10M (faults and reads an operation in the lag scans at 10% and in
  `ycsb-E`, a few percent past the window's top). No rate of the default arm's.
- (a) comparators ahead, every rep apart (`measure/cmp/rec-ooc-1280-num.txt`),
  rates: FASTER over `supdb-heldpart` in the shuffled load (2.02x at 3M,
  2.44x at 10M), the bursts at 10M (1.51x at 10% and 100%) and at 100% at
  3M (1.13x), and at 3M in `ycsb-A`, `-B`, `-F` (1.20x, 1.20x, 1.61x),
  `ycsbs-A`, `-B`, `-C`, `-D`, `-F` (1.05-1.40x) and the read's p99. No
  rate cell of LMDB's or RocksDB's leads `supdb`. The rest of the 117 are
  bytes on disk, device bytes and the counts an operation.
- First-point lag scans by rep, `supdb`: 3M 4.07e7 3.89e7 3.79e7; 10M
  2.65e6 2.37e6 5.5e6. The other supdb arms at 3M 3.0-4.3e7 with no slow
  rep; at 10M two shapes, about 2.5e6 and about 5.5e6, in three arms.
- The baseline's row of this class and bound
  (`release-measure:measure/rows/ooc/20261128T000943Z-b3a043d.json`, three
  days earlier) is a reading and no verdict: comparators' rate cells
  median 1.05x of theirs there, 86 of 289 comparator cells with reps apart.

## 19. Bounded row, 1 GiB, numbered keys, `5488cd3c`

- Command: `cd /home/user/h54/bench && TMPDIR=/home/user/base/tmp/h54-ooc-1024-num sh scripts/ooc.sh 1073741824 --out /home/user/base/h54rows`
- Start 2026-12-01T15:49:55Z, verdict `ooc.sh: bounded run under 1073741824 bytes banked`
  at 20:06:05Z (4 h 16 m), one sitting, no kill. Same boot.
- Row: `measure/rows-5488cd3/ooc/20261201T154958Z-5488cd3.json` (10 arms, rungs 3M and 10M, 3 reps).
- Gate (exit 1; `measure/logs/h54-ooc-1024-num-gate.txt`), 4 prior rows of class `.../b1024m`:
  `host: OUT OF BAND` (page-floor 535,124 pages/s against the window's
  538,399-633,095; seek-floor p99 70.5 µs against 74.6-124.8);
  `REGRESSED: 5 of 3136 quantities are worse than every row in the window; 15 withheld from the machine`;
  no band yet for 1775; 53 flagged better. The lines it names: the load's
  `device_bytes_per_byte` at 10M on five supdb arms and RocksDB (the
  stepped quantity); the page floor; and LMDB's own cells at 10M (bursts
  at 10% and 100%, `ycsbs-F`, its read's device time, its scan-mixed
  counts): the comparator below its window. Withheld: `lag-burst
  read_bytes_per_op` at 10% at 10M on four supdb arms (0.01 B/op against 0,
  the rotation's read), and cells of `supdb-nozpages` at 10M (lag scans at
  10% 5.7-6.4e5 entries/s against the window's 6.8e5-1.9e6; faults and
  reads an operation in `ycsb-E`, `ycsbs-E`). No rate of the default arm's.
- (a) comparators ahead, every rep apart (`measure/cmp/rec-ooc-1024-num.txt`),
  rates: FASTER over `supdb-heldpart` in the shuffled load (2.42x at 3M,
  2.70x at 10M), the bursts (1.57x at 100% at 3M; 1.51x and 1.44x at 10%
  and 100% at 10M), the read's p99 at both rungs, and at 3M `ycsb-A`, `-B`,
  `-F` (1.21x, 1.14x, 1.42x) and `ycsbs-A`, `-B`, `-C`, `-D`, `-F`
  (1.09-1.49x). No rate cell of LMDB's or RocksDB's leads `supdb`. The
  rest of the 191 are bytes on disk, device bytes and counts an operation.
- First-point lag scans by rep, `supdb`: 3M 2.45e7 3.87e7 3.96e7; 10M 2.8e6 2.2e6 2.35e6.

## 20. Full row, numbered keys, `5488cd3c`

- Command: `cd /home/user/h54/bench && TMPDIR=/home/user/base/tmp/h54-full-num ./target/release/bench run --scale full --reps 7 --top 3000000 --arms supdb,lmdb,rocksdb-tuned,supdb-ingest,lmdb-nosync,rocksdb-tuned-nosync --out /home/user/base/h54rows`
- Start 2026-12-01T20:06:33Z, row written by 2026-12-02T01:15:12Z; the run's
  own clock 18,518 s (5 h 09 m), one sitting, no kill, no `read-cold` pass
  taken again. Same boot (2.10GHz, up since 2026-12-01T01:37Z).
- Row: `measure/rows-5488cd3/full/20261201T200633Z-5488cd3.json`.
- Gate (exit 1; `measure/logs/h54-full-num-gate.txt`), 3 prior rows of the
  2.10GHz class, floors within the window (3 of 4, 1 above):
  `REGRESSED: 11 of 1372 quantities are worse than every row in the window`;
  no band yet for 769; 121 flagged better. Every line it names is the
  load's `device_bytes_per_byte` (the stepped quantity), on `supdb`,
  `supdb-ingest` and, as comparators below their window, LMDB without sync
  and RocksDB.
- (a) comparators ahead, every rep apart (`measure/cmp/rec-full-num.txt`),
  71 cells: bytes on disk, device bytes and the recovery opens at every
  rung in both groups, and one rate: RocksDB without sync over
  `supdb-ingest` in the burst at 1% at 3M (1.43x, 4.44e5 against 3.11e5 updates/s).
- No (b) or (c): the baseline's full rows are of the 2.30GHz class.

## 21. Full row, ids, `5488cd3c`, first attempt — cut by a restart, the boot lost

- Start 2026-12-02T01:15:34Z on the 2.10GHz boot; the worker and container
  were restarted at about 01:30Z (the run's last write 01:29:49Z; uptime 0
  at 01:30:16Z) inside a foreground wait, 14 minutes in, in rep 5 of the
  300,000 rung. That boot lasted 23 h 52 m. Not resumed: the container came
  back as `x86_64/intel-r-xeon-r-processor-2.30ghz/4c/16g/hypervisor`. Its
  ledger and partial row are kept out of the rows' directory on the machine and not here.

Boot of 2026-12-02T01:30Z, 2.30GHz class.

## 22. Full row, ids, `5488cd3c`, on the 2.30GHz boot — sittings and refusals

- Command (sitting 1): `cd /home/user/h54/bench && ./target/release/bench run --scale full --reps 7 --top 3000000 --arms supdb,lmdb,rocksdb-tuned,supdb-ingest,lmdb-nosync,rocksdb-tuned-nosync --keys ids --out /home/user/base/h54rows`;
  later sittings `./target/release/bench run --resume /home/user/base/h54rows/inflight/20261202T013032Z-5488cd3`.
  `SUPDB_AWS_ACCESS_KEY` and `SUPDB_AWS_SECRET_KEY` unset for each; the
  check inside the environment printed nothing.
- Each sitting's whole stderr and status: `measure/logs/full-ids-5488cd3/`.
- Sitting 1, 01:30:31Z to 02:01:45Z, exit 1: refused `lmdb at 1000000`
  (rep 2), 12 of 32 after 16 of 32. Second attempts that passed before it:
  `supdb 30000`, `lmdb 100000`, `lmdb-nosync 1000000`.
- Sitting 2, 02:01:54Z to 03:09:49Z, exit 1, taken up at rep 2 of
  1,000,000: refused `supdb at 3000000` (warm-up), 8 of 32 after 15 of 32.
  Second attempt that passed: `lmdb 3000000`.
- Sitting 3, 03:10:03Z to 04:58:42Z, exit 1, taken up at rep 1 of
  3,000,000; reps 1 to 4 of that rung are in the ledger: refused
  `lmdb-nosync at 3000000` (rep 5), 16 of 32 after 18 of 32. Second
  attempts that passed: `supdb 3000000` twice, `rocksdb-tuned 3000000`.
- Count so far: three refusals in the row, one at 1,000,000 and two at
  3,000,000; seven first attempts failed and passed at the second.
- Probe with no run in flight, 05:07Z, uptime 3 h 37 m
  (`measure/probe/machine-20261202T0507Z.txt`,
  `measure/probe/cold_curve-20261202T0507Z.txt`):
  `./target/release/bench machine`, `lscpu | grep -i -E "model name|cache|^CPU\(s\)"`,
  then `cargo build --release --example cold_curve` (a target directory of
  its own, 7 m 23 s by cargo's line) and
  `cold_curve supdb,lmdb 3000000 256 32` and the same at `1000000`.
  lscpu: L2 8 MiB (4 instances), L3 504 MiB (1 instance); `bench machine`
  reads l2 2097152, l3 528482304. The curve's churn is 4 x 504 MiB x 2,
  123 to 135 ms; cold over warm at the first get: supdb 1261/58 ns at 3M
  and 1179/52 at 1M, LMDB 2613/939 and 2571/771.
- Correction to sitting 3 above: by the run's own numbering the refusal was
  in rep 4 of 3,000,000 and the ledger then held reps 0 to 3 of that rung
  (sitting 4's first lines: "rep 4 at 3000000 was cut after
  supdb,lmdb,rocksdb-tuned,supdb-ingest,rocksdb-tuned-nosync; taken again whole").
- Sitting 4, 05:08:40Z to 06:28:05Z, exit 1, taken up at rep 4 of
  3,000,000; reps 4 and 5 landed: refused `lmdb at 3000000` in rep 6, 14 of
  32 after 6 of 32. Second attempt that passed: `lmdb 3000000`.
- The coordinator's word of 12:10 AM Eastern: no stop at a third refusal at
  a rung; resume until the row lands; stop only if one rep is refused three
  times running.
- Count so far: four refusals (lmdb 1M; supdb, lmdb-nosync, lmdb at 3M);
  eight first attempts failed and passed at the second.
- Sitting 5, 06:28:21Z to 07:27:09Z, exit 0, taken up at rep 6 of
  3,000,000 (taken again whole); reps 6 and 7 landed with no second
  attempt and the row was written: "banked rungs through 3000000". The
  run's own clock at the end of sitting 5: 3,527 s.
- Row: `measure/rows-5488cd3/full/20261202T013032Z-5488cd3.json` (kills 0,
  later sittings 4). One boot, 2.30GHz, up since 2026-12-02T01:30Z.
- Cold cells in this row, from the five sittings' `coldread` lines: 297
  passes said their reads were cold (8 a rung and arm below 3,000,000; at
  3,000,000 nine for `supdb`, `lmdb`, `lmdb-nosync` and ten for the other
  three, the cut reps' passes taken again among them); 8 of those at the
  second attempt (supdb 30k; lmdb 100k; lmdb-nosync 1M; lmdb 3M twice;
  supdb 3M twice; rocksdb-tuned 3M); 4 passes refused after two attempts
  (lmdb 1M; supdb, lmdb-nosync, lmdb at 3M). No rep was refused twice.
- Gate `bench gate <row> --runs runs` (exit 0; `measure/logs/h54-full-ids-gate.txt`):
  0 prior rows of the class with ids in the checkout's `runs`, no band for
  any of 1372 quantities: `ok: nothing worse than the window (0 flagged)`.
- (a) comparators ahead, every rep apart (`measure/cmp/rec-full-ids.txt`),
  70 cells: bytes on disk, device bytes and the recovery opens; no rate.
- A reading, not a verdict, against the baseline's full ids row of this
  class (`20261128T193807Z-b3a043d`, another boot; floor
  `floor-supdb-core-ids`; `measure/cmp/rec-full-ids-vs-baseline.txt`): the
  comparators' rates here are 1.157x the baseline's by the median (tenth to
  ninetieth percentile 0.998x to 1.463x). (b) none. (c) past the floor
  with every rep apart, 9 cells, 5 of them with a comparator moved the same
  way; the four that stand: `supdb` 30k scan-lag updates at 10% 1.26x, 100k
  reads 2t 1.66x, 3M recover open 0.69x; `supdb-ingest` 30k scan 3t 1.74x.
  The mixes, `read-cold` and the load's device bytes are stepped by #49 and
  not compared (468 cells).

## 23. Bounded row, 1.25 GiB, ids, `5488cd3c`

- Command: `cd /home/user/h54/bench && TMPDIR=/home/user/base/tmp/h54-ooc-1280-ids sh scripts/ooc.sh 1342177280 --keys ids --out /home/user/base/h54rows`
  (the two `SUPDB_AWS_*` variables unset; the check printed nothing).
- Start 2026-12-02T07:28:05Z, verdict `ooc.sh: bounded run under 1342177280 bytes banked`,
  end 11:08:54Z; the run's own clock 13,240 s. One sitting, no kill. Same
  boot as section 22 (2.30GHz, up since 2026-12-02T01:30Z). No cold cell in
  a bounded row.
- Row: `measure/rows-5488cd3/ooc/20261202T072813Z-5488cd3.json`.
- Gate `bench gate <row> --runs runs` (exit 0; `measure/logs/h54-ooc-1280-ids-gate.txt`):
  0 prior rows of class `.../2.30ghz/.../b1280m/kids`, no band for any of
  3129 quantities: `ok: nothing worse than the window (0 flagged)`.
- (a) comparators ahead, every rep apart (`measure/cmp/rec-ooc-1280-ids.txt`),
  167 cells; the rates: LMDB (no readahead) over `supdb` in the scan at
  100% lag at 3M, 2.53x (1.148e7 against 4.539e6 entries/s; by rep LMDB
  1.13e7 1.15e7 1.27e7, `supdb` 6.77e6 3.69e6 4.54e6, `supdb-noadvice`
  2.27e7 1.5e7 1.62e7); FASTER over `supdb-heldpart` in the shuffled load
  (1.38x at 3M, 1.74x at 10M), `ycsb-A` at 3M (1.42x), the burst at 100% at
  10M (1.56x) and the read's p99 at both rungs. The rest are bytes on
  disk, device bytes and the counts an operation.
- The LMDB cell is not the head's alone. The same cell at C0: the
  baseline's row of this bound and key shape
  (`release-measure:measure/rows/ooc/20261128T072548Z-b3a043d.json`,
  2.10GHz) reads `supdb` 4.27e6 4.73e6 4.29e6 against LMDB 1.27e7 1.3e7
  1.28e7; the alternated sittings of section 17 at 3M ids
  (`measure/bsit/b1280m-ids-3000000-*.out`) read `supdb` 5.37e6 and 3.15e6
  at `4485d54e` and 2.09e6 and 4.24e6 at C0, LMDB 1.37e7 to 1.41e7. With
  numbered keys (section 18) the cell reads `supdb` ahead.
- First-point lag scans by rep and the 100% point, every arm:
  `measure/cmp/ooc-1280-ids-lagscan-by-rep.txt`. `supdb` at lag 0: 3M
  2.52e7 3.07e7 3.08e7; 10M 2.45e6 4.06e6 2.92e6. No rep of a supdb arm at
  3M below 1.97e7.
- No baseline row of this class for (b) and (c): the baseline's bounded
  ids rows are of the 2.10GHz class.

## 24. Bounded row, 1 GiB, ids, `5488cd3c`

- Command: `cd /home/user/h54/bench && TMPDIR=/home/user/base/tmp/h54-ooc-1024-ids sh scripts/ooc.sh 1073741824 --keys ids --out /home/user/base/h54rows`
  (the two `SUPDB_AWS_*` variables unset; the check printed nothing).
- Start 2026-12-02T11:09:54Z, verdict `ooc.sh: bounded run under 1073741824 bytes banked`,
  end 15:42:39Z. One sitting, no kill. Same boot (2.30GHz, up since
  2026-12-02T01:30Z).
- Row: `measure/rows-5488cd3/ooc/20261202T110956Z-5488cd3.json`.
- Gate (exit 0; `measure/logs/h54-ooc-1024-ids-gate.txt`): 0 prior rows of
  class `.../2.30ghz/.../b1024m/kids`, no band for any of 3122 quantities:
  `ok: nothing worse than the window (0 flagged)`.
- (a) comparators ahead, every rep apart (`measure/cmp/rec-ooc-1024-ids.txt`),
  198 cells; the rates: LMDB (no readahead) over `supdb` in the scan at
  100% lag at 3M, 3.03x (by rep LMDB 1.58e7 1.43e7 1.44e7, `supdb` 4.74e6
  7.23e6 2.02e6, `supdb-noadvice` 1.97e7 6.21e6 1.4e7), the cell of
  section 23, which the alternated sittings of section 17 under this bound
  (`measure/bsit/b1024m-ids-3000000-*.out`) read at C0 as well (`supdb`
  5.17e6 and 5.27e6 at C0, 4.62e6 and 5.05e6 at `4485d54e`); RocksDB over
  `supdb` in the burst at 100% at 3M, 1.03x and with lz4 1.13x (by rep
  `supdb` 2.35e5 2.33e5 2.38e5, RocksDB 2.43e5 2.39e5 2.43e5, lz4 2.86e5
  2.66e5 2.5e5; `supdb-noadvice` 4.89e5 3.73e5 4.59e5); FASTER over
  `supdb-heldpart` in the shuffled load at 10M (1.62x), the burst at 100%
  (1.35x at 3M, 1.70x at 10M), `ycsb-F` at 3M (1.45x) and the read's p99.
- Lag scans by rep, every arm: `measure/cmp/ooc-1024-ids-lagscan-by-rep.txt`.
  `supdb` at lag 0: 3M 2.35e7 2.55e7 1.68e7; 10M 2.42e6 3.39e6 3.03e6.
- No baseline row of this class for (b) and (c).

## 25. What is left, as the coordinator set it at 10:46 AM Eastern, 2 Dec

Remaining runs, at `5488cd3c`, head only, held in the foreground:
1. The floors (`measure/tools/floor54.sh`, started 2026-12-02T15:43:37Z,
   tables in `/home/user/base/pairs54`, log `/home/user/base/logs/floor54.log`).
2. The three quick rows: numbered, ids, encrypted (the enc build with
   nothing running; `deps.sh openssl` first). A row the cold cell ends is
   resumed from its ledger; refusals and second attempts counted by arm
   and rung.

The hand-in, after the last row:
3. `git fetch origin claude/supdb-pretag-coordination-4qj5t4 && git merge --no-edit FETCH_HEAD`
   into this branch first. Every commit signed; no `git commit-tree`.
4. Bank the head's rows of record at `5488cd3c`: each row of
   `measure/rows-5488cd3/` copied to `bench/runs/<scale>/` under the name
   the suite gave it (four bounded rows, two full rows, three quick rows;
   no C0 row, no pairing table, no row of `4485d54e` or earlier). The
   report says each row's gate line. A row with a kill is not banked.
5. Redraw the figures once (`sh bench/scripts/figures.sh`), then
   `sh scripts/check.sh bench lists` green on this branch (`lint` too if a
   script was touched); `sh scripts/deps.sh` and its `all deps ready` if
   the container is fresh.
6. Everything else stays under `measure/` as working notes; the report
   says which paths are which.
7. Pull request from `claude/supdb-pretag-measure` into
   `claude/supdb-pretag-coordination-4qj5t4` (never main), only when step 5
   is green; description factual, current, simple; the attribution footer.
8. Report with the request's number: what changed; the command and commit
   of each figure quoted; the checks and their last lines; the cold cell's
   final counts (passes, second attempts, refusals, by arm and rung, all
   rows); every comparator lead with reps apart, by row; what is left open
   and why.
9. After the coordinator says it is merged: read that it is, and that the
   branch is gone (`git ls-remote origin claude/supdb-pretag-measure`), say
   so if either is not, and archive this session by its own id only.

`SUPDB_AWS_ACCESS_KEY` and `SUPDB_AWS_SECRET_KEY` stay unset for every
command and are named only. If the boot is lost, take up at the first item
not whole and tell the coordinator the class.

## 26. Noise floors at `5488cd3c`, 2.30GHz class

- Queue: `measure/tools/floor54.sh` (the run sheet 4.4's loops with the
  head's binary, one pairing at a time, `RESUME=1`, a TMPDIR per pairing),
  started 2026-12-02T15:43:37Z, `QUEUE DONE` 19:44:27Z, exit 0. Same boot
  (up since 2026-12-02T01:30Z). The two `SUPDB_AWS_*` variables unset.
- Core, each call `NAME=floor-supdb-core-$K sh scripts/pair.sh supdb supdb $SIZE --reps 7 --keys $K --passes load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag,recover --pairs ' '`:
  numbered 10k to 3M 15:43:37Z to 16:43:15Z, ids to 17:52:19Z.
- Bounded, each call `NAME=floor-supdb-b$((B >> 20))m-$K sh scripts/pair.sh supdb supdb $SIZE --bound $B --ops-div 10 --reps 3 --keys $K --passes load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag --pairs ' '`,
  B 1073741824 and 1342177280, numbered and ids, 3M and 10M: 17:52:19Z to 19:44:27Z.
- All 20 pairings exit 0, 40 tables whole, no kill. Tables and heads:
  `measure/pairs54/`; times per pairing: `measure/logs/floor54.log`.

## 27. Quick row, numbered keys, `5488cd3c`

- Command: `cd /home/user/h54 && sh scripts/check.sh quick` (sitting 1), then
  `cd /home/user/h54/bench && ./target/release/bench run --resume runs-ci/inflight/20261202T195320Z-5488cd3`
  (the group's own command would remove `runs-ci` and the ledger with it);
  the gate run by hand after. The two `SUPDB_AWS_*` variables unset. Same
  boot (2.30GHz, up since 2026-12-02T01:30Z).
- Four sittings, each one's whole stderr in `measure/logs/quick-num-5488cd3/`:
  1. 19:53:18Z to 20:06:51Z, refused `lmdb at 100000` (rep 5), 21 of 32
     after 20 of 32; 12 second attempts passed before it.
  2. 20:07:08Z to 20:11:13Z, refused `supdb-heldnoframes at 300000` (rep 0,
     the warm-up), 18 of 32 after 19 of 32; 2 second attempts passed.
  3. 20:11:18Z to 20:14:53Z, rep 0 landed; refused `supdb-noadvice at 300000`
     (rep 1), 14 of 32 after 12 of 32.
  4. 20:15:00Z to 20:29:45Z, exit 0, 13 second attempts passed; row written.
- Row: `measure/rows-5488cd3/quick/20261202T195320Z-5488cd3.json`.
- Cold cells: 386 passes said cold, 27 of them at the second attempt
  (lmdb 300k x2; lmdb-nosync 30k; rocksdb-tuned 100k, 300k x2;
  rocksdb-tuned-nosync 10k, 100k x2; supdb 300k; supdb-cache256 300k;
  supdb-forms 300k; supdb-heldnoframes 300k x4; supdb-ingest 10k, 100k;
  supdb-noadvice 100k; supdb-nosnap 30k x2; supdb-nozpages 300k;
  supdb-settle 30k x2, 100k, 300k x2); 3 refused (lmdb 100k;
  supdb-heldnoframes 300k; supdb-noadvice 300k). No rep refused twice.
- Gate `bench gate runs-ci/quick/<row> --runs runs` (exit 1;
  `measure/logs/h54-quick-num-gate.txt`), 10 prior rows of the class:
  `host: OUT OF BAND -- mem-floor ops_per_s median 5460762 against the window's medians [6962337, 21764407]; page-floor pages_per_s median 645300 against the window's medians [725732, 882657]`;
  `comparators: 18 below their window`;
  `REGRESSED: 40 of 2288 quantities are worse than every row in the window; 7 withheld from the machine`.
  The 40 are the load's `device_bytes_per_byte` on the ten supdb arms at
  the four rungs (the stepped quantity). The other lines it prints are the
  two floors and comparators' cells (FASTER, RocksDB).
- The host read slower in this row than in the baseline's quick row of
  the class (`20261128T110128Z-b3a043d`): mem-floor 0.53x, wal-floor
  0.72x, page-floor 0.84x; the comparators' rate cells 0.80x by the median
  (tenth to ninetieth percentile 0.58x to 1.02x), 94 of 456 with every rep
  apart. The full row of ids earlier on this boot read the comparators at
  1.16x of the baseline's. So the reading against the baseline
  (`measure/cmp/rec-quick-num-vs-baseline.txt`) is no verdict in either
  direction and its lists are not quoted.
- (a) comparators ahead, every rep apart (`measure/cmp/rec-quick-num.txt`),
  53 cells; the rates: FASTER over `supdb-heldnoframes` in `read-cold` at
  10,000 (1.23x), `ycsbs-B` at 10,000 (2.10x), `threads-A` at 30,000 (1.14x
  at 1t, 1.29x at 3t), `ycsb-F` at 300,000 (1.49x). The rest are bytes on
  disk, device bytes and the recovery opens.
- NOT BANKED (the coordinator's word of 3:32 PM Eastern, 2 Dec): a row
  whose gate says `host: OUT OF BAND` is kept under `measure/` as a record
  and not copied to `bench/runs`. For the rows to come: quick ids finishes
  and banks only if its floors are in the window; before the encrypted row
  and before any retake, a probe with nothing running
  (`bench run --scale quick --top 10000 --bottom 10000 --reps 1 --arms supdb,lmdb --out DIR`),
  its mem-floor and page-floor read against the window's medians
  ([6962337, 21764407] and [725732, 882657]); in: take the row; out: wait
  thirty minutes and probe again; after three probes out in a row, stop
  waiting and hand in with the rows that banked, naming the missing quick
  rows and why. If the boot is lost and the new host is in the window, the
  three quick rows are taken there.

## 28. Quick row, ids, `5488cd3c`

- Command: `cd /home/user/h54 && KEYS=ids sh scripts/check.sh quick`,
  2026-12-02T20:30:39Z to 21:00:15Z, one sitting, exit 0
  (`all checks passed: quick`), no kill, no refusal. Same boot.
- Row: `measure/rows-5488cd3/quick/20261202T203040Z-5488cd3.json`.
- Gate, from the group's own output (`measure/logs/h54-quick-ids-gate.txt`):
  class `.../2.30ghz/4c/16g/hypervisor/kids`, 0 prior rows;
  `host: no floor in band yet (4 floor quantities); the verdict stands on the engine's alone`;
  `ok: nothing worse than the window (0 flagged)`.
- The row's floors by the median: mem-floor 6,710,129 ops/s, page-floor
  699,775 pages/s, wal-floor 1,651,271, scan-floor 1.58e10. The ids class
  has no window; against the numbered class's window medians the gate of
  section 27 printed ([6962337, 21764407] and [725732, 882657]) both read
  below the bottom, by 4%.
- Cold cells: 360 passes said cold, 7 at the second attempt (faster 300k;
  rocksdb-tuned 100k, 300k; rocksdb-tuned-nosync 100k, 300k; supdb-forms
  300k; supdb-settle 300k); none refused.
- (a) comparators ahead, every rep apart: `measure/cmp/rec-quick-ids.txt`.

## 29. What banks, by the rule of 3:32 PM Eastern, 2 Dec

- Merged `claude/supdb-pretag-coordination-4qj5t4` into this branch (`43d8b19`).
- In `bench/runs` at `5488cd3c`: full numbered `20261201T200633Z`, full ids
  `20261202T013032Z`, bounded 1.25 GiB numbered `20261201T124253Z`, bounded
  1.25 GiB ids `20261202T072813Z`, bounded 1 GiB ids `20261202T110956Z`.
- Records only, under `measure/rows-5488cd3/`: bounded 1 GiB numbered
  `20261201T154958Z` (its gate: `host: OUT OF BAND -- page-floor pages_per_s median 535124 against the window's medians [538399, 633095]; seek-floor p99_us median 70.46 against the window's medians [74.59, 124.81]`,
  section 19); quick numbered and quick ids (sections 27, 28).
- Floors probes with nothing running, `bench run --scale quick --top 10000 --bottom 10000 --reps 1 --arms supdb,lmdb`,
  read against [6962337, 21764407] and [725732, 882657]:
  1. 21:00:40Z: mem-floor 6,470,641, page-floor 684,007. Out.
  2. 21:30:22Z: mem-floor 5,411,850, page-floor 642,994. Out.
- Corrected by the coordinator at 4:43 PM Eastern: the gate's
  `host: OUT OF BAND` withholds verdicts and does not decide banking; what
  is not banked is a row from a disturbed machine (the two quick rows of
  this afternoon). The bounded 1 GiB numbered row `20261201T154958Z` is
  banked, with its gate line in the report. Banked: four bounded rows and
  two full rows.
- Probe 3, 22:00:28Z: mem-floor 4,690,963, page-floor 594,541. Out. Three
  out in a row: the waiting stops here. Not taken at `5488cd3c`: the
  encrypted quick row and the retakes of quick numbered and quick ids. The
  probes' rows: `measure/probe/floors/`.

## 30. The end of this log

Banked in `bench/runs` at `5488cd3c` (six rows, none with a kill):
- full numbered `full/20261201T200633Z` (2.10GHz), section 20;
- full ids `full/20261202T013032Z` (2.30GHz, five sittings), section 22;
- bounded 1.25 GiB numbered `ooc/20261201T124253Z` (2.10GHz), section 18;
- bounded 1 GiB numbered `ooc/20261201T154958Z` (2.10GHz), section 19;
- bounded 1.25 GiB ids `ooc/20261202T072813Z` (2.30GHz), section 23;
- bounded 1 GiB ids `ooc/20261202T110956Z` (2.30GHz), section 24.

Records, not in the series: quick numbered `20261202T195320Z` and quick
ids `20261202T203040Z` at `5488cd3c` (`measure/rows-5488cd3/quick/`),
taken while the host read its floors below the numbered class's window
(sections 27 to 29).

Not run at `5488cd3c`, and why: the encrypted roster's quick row and the
retakes of the two quick rows. Three floors probes thirty minutes apart
(21:00Z, 21:30Z, 22:00Z on 2 Dec) each read the host out of the window,
and the coordinator's bound on the waiting ended there. No C0 long row was
taken at any commit (the comparison with the freeze is the alternated
sittings of section 17 and the quick pairs at `4485d54e`, sections 14 to
16). A cost count was never this session's.

Also here: the noise floors at `5488cd3c` (`measure/pairs54/`, section
26); the cold cell's counts by row, arm and rung
(`measure/cmp/coldcell-counts.txt`): full numbered 288 passes, none taken
again; full ids 297 passes, 8 at the second attempt, 4 refused; quick
numbered 386, 27, 3; quick ids 360, 7, 0.

The hand-in: the coordination branch merged in (`43d8b19`); figures redrawn
once (`sh bench/scripts/figures.sh`: `figures: drawn into ../docs/figures (3117 figures)`);
`sh scripts/check.sh bench lists`: the `bench` group `all checks passed: build test lint figures`,
`lists` red on a shallow clone (`base: this clone is shallow`), then after
`git fetch --unshallow` `sh scripts/check.sh lists`:
`signed: the 677 commits after the base each carry a signature`,
`all checks passed: lists` (`measure/logs/handin-check-*.txt`). Pull
request 51 into `claude/supdb-pretag-coordination-4qj5t4`.

What stays on main and what is working notes: `bench/runs/full/*-5488cd3.json`,
`bench/runs/ooc/*-5488cd3.json` and `docs/figures/` stay; everything under
`measure/` is working notes.
