# The spill pass: the count against C0, read by function

Phase 1's last step (`release/phase1.md`, "What every commit is held to"):
the merged tree counted against C0, every gained function read by
instruction, and what is not work that moved, padding or register
allocation taken back.

## The counts

- `sh scripts/cost.sh b3a043dc` at `1701c3f`: every probe's total down,
  fourteen functions up past their slack.
- `sh scripts/cost.sh b3a043dc` at `ef7b425`, with the fixes below
  (`3694dd6`): the totals an operation against C0 are read −74, read_z −99,
  read_s −70, scan −365, scan_long −364, scan_z −389, scan_long_z −5,575,
  scan_s −135, scan_long_s −135, load_durable and load_buffered −2.5,
  commit_durable and commit_buffered −3.3, work −65, merge −64, land −42,
  seal −18, scan_at −207. The merge probe's total follows how many of the
  writer's operations end while a replaced state waits on the upkeep
  thread's pin (37,317 sweeps at C0 in this count against 75,039 at the
  head), so its total is not one number: two counts of `1701c3f`'s two
  binaries read −80 and −106.

The count is red by name against C0 and stays so: `scripts/cost-diff.py`
holds each function to its own count, and a function whose callee was
inlined into it gains whatever the callee lost. Nothing declares that to
the count (`scripts/raises.txt` is the lists' file, and a `~` line in
`scripts/cost-hot.txt` is a bound on what moves between two runs of one
build). The pull request names each, as below.

## How each was read

Both sides' kept probe binaries run again under callgrind with
`--dump-instr=yes`, as `scripts/cost.sh` runs them (the page cache dropped,
the probe's toggle), the rerun held to the count's own per-function totals;
each address's instructions laid on its inline frames (`addr2line -f -i`),
and the two sides compared by frame, by source line and by disassembly.
A second reader then tried to refute each reading from the first's files or
its own reruns. The scripts are in `release/findings/spill-pass/`
(`instr.py`, `attr.py`, `calls.py`, `run-merge.sh`), and every reading with
its check, as written, in `readings.json` there (`SPILL` stands for the
readers' scratch directory, which is not kept).

## What was taken back (`3694dd6`)

| function | probe | at `1701c3f` against C0 | read as | change | after |
|---|---|---|---|---|---|
| `Reader::sync_log` | land, work | +1.95 and +0.06 an op | a `vzeroupper` before both calls of the log's loop and before the return: `rebase_tables`, inlined, moves the tables with a 32-byte vector move, and its refusals' inlined drop let that state reach the loop with no call between. At C0 the drop was a call | `Reader::rebase_tables` is `#[inline(never)]` | `sync_log` with `rebase_tables` +0.25 an op on land, which is `Reader::fbytes` inlined (its own symbol −1.15); −0.08 on work |
| `Reader::patch_block` | land | +0.38 an op | a `vzeroupper` before the early return (12,456 of 12,459 calls), from `splice_run`'s vector code, inlined once `fold_piece_block`, its other caller, went; and two argument stores in the prologue | `Reader::splice_run` is `#[inline(never)]`, as it stood at C0 | −6 instructions over the run |
| `Db::append_batch` | the loads and commits | +13.85 an op, of which 9.01 is its own loop, inlined into the suite's `write_batch` at C0 | the length check's fold (the hostile-input fix, 3.83 an op) and a `vzeroupper` before every record's call, which the fold's vector state forced | `batch_fits` is `#[inline(never)]` | `append_batch` +9.02 and `batch_fits` +3.83: the loop that moved and the check, no more |
| `Readers::oldest_for` | merge, land | within its bound | the saves of three registers at entry, on the remembered pin's answer, for a walk it does not take | the walk is `Readers::oldest_walk`, a function of its own | 11 instructions a sweep fewer on merge: by address, 54 a sweep and 17 a node with the answer inlined into `sweep_retired_states` (75,034 sweeps, 100,059 nodes), where `1701c3f` ran 45 and 17 in the sweep and 20 in `oldest_for` |
| `merge_walk::main` | merge | +1.0 an op at one schedule, past its bound of 1.1 at another | the write's length check (+2 an append, the hostile-input fix), less two removals inlined beside it, plus the probe's own shuffle reloading its length from the stack on the head only | the probe's shuffle is a function of its own | +2.0 an op, which is the length check alone |

## What stands, and why

Inlining that moved, the function with what moved net at or under zero:

| function | probe | gain an op | what moved | net an op |
|---|---|---|---|---|
| `ZFile::open_group_with` | read_z, scan_z, scan_long_z | +11.9, +101, +3,536 | `ZMemo::get` in (one call site left once `memo_first` went) | −15.6, −178, −3,924 |
| `Reader::pwalk_seek` | scan_z, scan_long_z, scan_s, scan_long_s | +133, +133, +7, +7 | `ZCursor::seek` in | −18, −18, −24, −24 |
| `SegmentWriter::end_with` | merge | +63.7 | `flatindex::key_hash` and `BigVec::push` in | −24 |
| `Db::seal_table::{closure#4}` | merge | +7.5 | `MemTable::chunk_prev` in | −6.5 |
| `seal_probe::seal` | seal | +58.0 | `key_hash`, `BigVec::push` and `SegmentWriter::finish` in | −16 |
| `Blob::scan_at_in` | scan_at | +5,367 | the walk out of `scan_at_probe::scans` (`#[inline(never)]`, `08b2899`) | −207 |
| `BuildCtx::materialize` | land | +1.35 | `overlay_all` and `filed_cuts` in | −0.28 |
| `Reader::rebase_tables`, `Readers::oldest_walk`, `batch_fits` | several | new names | out of `sync_log`, `oldest_for` and `append_batch`, above | above |
| `Reader::snapshot_to`, `vault::sync_dir`, `Maint::answer`, `MemTable::len`, `Reader::sweep_retired_snaps`, `Reader::sweep_retired_states`, `retire_state`, `Blob`'s `Sec::get` | land, commits | a few hundred over the run each | a callee in, a rename (`sync_dir_as`), a second call where one was inlined, `oldest_for`'s answer in | at or under zero |

Layout and register assignment, no source work added, the probe's total
down:

| function | probe | gain | read as |
|---|---|---|---|
| `Reader::build_over` | work | +0.33 an op | one 8-byte `nop` a key, the pad that aligns the tie scan's inner loop, which at C0 fell on an aligned address |
| `ZCursor::stride_seek` | scan_s, scan_long_s | +3 a scan | `ZCursor::new`'s stores of the same values in another form, after the struct lost a `bool` |
| `SnapBounds::cuts_of` | land | +0.08 an op | one `add` a key: the loop's index moved from `r15` to `r13`, and the `lea` that scales it was split |
| `Db::finish_hand` | commits | +100 over the run | one `jmp` to a shared epilogue |

Checks a wrong answer needed (the hostile-input fixes, `release/findings/hostile-input.md`):

| function | probe | gain | the check |
|---|---|---|---|
| `batch_fits` | loads, commits | 3.83 an op | a batch's key and value lengths, one branchless pass |
| `merge_walk::main` (`Db::append` inlined) | merge | 2.0 an append | a write's key and value lengths |
| `SegmentWriter::end_with` | merge | 2.0 a key, inside the row above | a run's extent against its 32-bit length |
| `Blob::open_with` | land | +270 over the run | the superblock's offsets |

## The gate

On `ef7b425`: recorded in `release/HANDOFF.md`'s rounds table.
