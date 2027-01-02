Working files of the 0.2.0 release, kept here for the session that finishes it.
TEMPORARY: remove this folder (git rm -r handover) before the release's request is opened. Nothing in the repository reads it.

USING IT
  The scripts name one scratch folder by its path. Copy this folder's contents into a scratch folder of your own and change the name:
    cp -r handover/. "$S"/ && grep -rlF /tmp/claude-0/s/421441576544/scratchpad "$S" | xargs sed -i "s#/tmp/claude-0/s/421441576544/scratchpad#$S#g"
  Messages for other machines are printed by the message makers; each wants a commit as its full 40 digits.

FOLDERS
  rows2/      The release's result rows. rowmsg.py prints the message that gives a machine its rows of bench/scripts/final_rows.py;
              take.sh SHORT brings the pushed rows of a commit into the tree; name.py names them in the pages and the tests;
              fastertab.py, longtab.py, items.py, lost.py, q.py, turned.py, floors.py, longcmp.py compute the figures the documents quote.
              msg010.py prints the message for a comparison with 0.1.0 (three machines: synced, unsynced, bounded).
              pairmsg.py and boxmsg.py pair two commits in memory, and in small memory groups (after/container.sh).
              pr.md is the draft of the request's text. Its <...> places are to be filled from the final commit's own results.
  look/       An experiment not yet run: when a store under a memory limit gives up the copies it keeps for scans.
              look.patch applies at 5356d7e75 (git switch --detach 5356d7e75; git apply look/look.patch); look.sh runs it, look.py reads it.
              The variants are letters in the program's name: x as it is; p gives the copies up where the last reads were reads by key;
              m takes main's rule for how long point reads count, in all three places that ask; g, h, c in one place each.
              FIRST=1 python3 look/msg.py 13 45 "i100=8" x p m c g h pm pc pg   prints the message with the files; without FIRST the others'.
              Machines 04 14 07 09 11: the same. 01 06: "n100=10" x p m c g h pm. 03: "i125=8 n125=8" x p m pm.
              10: "n000=5 i000=5" x p m pm; 08 the same with ARM=supdb-nosync.
  storm/      storm.sh: many stores over random ids under 1 GiB, one a process; read.py and sep.py read them.
  bis/        shapes2.sh: a small, a tenth and a whole rewrite in the shape of a limited row, every run's value on its own (eachrun.py);
              multi.py and put.sh build one program out of several commits of main and 0.1.0; lab/main.rs times one thing at a time.
  hand/       Bring a machine's folder in (folder.sh NN FOLDER) and read medians and ratios out of rows.
  patches/    pair010.patch: the suite with 0.1.0's engine beside the branch's in one program.
              pins-texts.py: three texts for the documents whose COMMIT and figures are to be measured at the final commit
              with a release build (beside_scans in small memory groups).
              lean-read.patch: another shape of a handle's short read beside writers, for speed alone: unfinished, not tested, not timed.
              patch -p1 takes all of it over this branch but the last piece of src/db/tests/shared_table.rs, which is to be put in by hand.
  rehearse/   Every kind of final row at 10,000 keys, and a forged whole set to try the pages' writer on. Never commit a forged row.
  short/      Every unit test by itself in a memory group that another program has mostly filled.
  iso/        cost-lite.sh: the instruction count by function against a base, run locally; nothing may run beside it.
  tests/      zz_pins.rs: readers beside a writer at full speed, each value held to what one state may hold. Put it into tests/ to run it
              (ZZ_SEED and the other variables are read at its top); never commit it there.

THE ROWS
  35 rows, python3 bench/scripts/final_rows.py with no name lists them. All at one commit, the release's own, on clean trees.
  Every machine: as root mount -o remount,barrier=1 / before its rows and after every restart. The script refuses a nobarrier mount.
  The 16 limit-* rows on one processor model, and each row on the model of its -ids twin. held-out first, on a 2.60 GHz machine.
  Hours: about 7 for each limit-*-10m-durable, 8 for memory-3m-durable, 7 for memory-to-1m-durable, 3 to 4 for the others, 1 to 2 for long-*.
  Then: rows2/take.sh SHORT; python3 rows2/name.py SHORT; in bench: bench readme --write ../README.md; sh bench/scripts/figures.sh.
  Nine tests of bench/src/readme.rs wait for these rows and are red until they are named.

PASSAGES TO REFILL FROM THE NEW ROWS (line numbers as of 38bb50521)
  - ROADMAP.md 11-14: the commits of 'the full rows' and 'the bounded rows', once README is printed from the new rows.
  - ROADMAP.md 23-37: commits beside a reader: 1.1 to 2.6, three and a half times, 3.9 / 2.4 / 5.8 / 4.2, the writer's 1.25 to 2.6, the reader's three to eight, and FASTER's half to four fifths and 15 to 23% (rows of `supdb-heldinplace`). Your uncommitted row 20270101T153957Z reads 2.42 where the text has 4.2.
  - ROADMAP.md 58-67: the open: two hundred and nearly three hundred times LMDB's, 12 to 90%, 8 / 1 / 15 of 24, two to five times, and the cold open from 30,000 keys.
  - ROADMAP.md 113-119: the mixes beside FASTER, 0.67 to 1.19 and D's 0.67 to 0.81 (rows of `supdb-heldinplace`).
  - ROADMAP.md 133-137: cold point reads beside FASTER, 0.72 and 0.59 to 0.67; warm 0.95 to 0.98 at three million (rows of `supdb-heldinplace`).
  - ROADMAP.md 155-156: 'At ten million it leads the full rewrite's burst'.
  - ROADMAP.md 160-163: absent keys beside FASTER, 0.09, 0.45 and 0.57.
  - ROADMAP.md 164-170: beside a paced writer, 10 to 24 in a hundred, a quarter, 2.0 to 2.9 and 1.1 to 1.9 (rows of `supdb-heldinplace`).
  - ROADMAP.md 171-180: small bursts: eight times, twice, 1.2 to 1.4, two and a half times, and a third of a millisecond (rows of `supdb-heldinplace`).
  - ROADMAP.md 191-195: the shuffled load beside FASTER in memory. No committed row holds `supdb-heldpartinplace` there, so the item cites nothing yet: name the row or the command once it is in.
  - ROADMAP.md 196-200: the longest commits of a scattered load, 2.3 / four / twice / half again, and 1.3 to 2 beside a reader (rows of `supdb-heldinplace`).
  - ROADMAP.md 216-225: buffered bursts: three quarters, three times, 2.3 times, 0.72 and 0.73, 0.54 to 0.82.
  - ROADMAP.md 226-233: the buffered arm beside LMDB: three tenths, 1.4 to 2.2, two to eleven times, 0.36 and 0.33.
  - ROADMAP.md 234-238: a commit an operation beside small write buffers, 1.5 to 1.8 and 1.6 times.
  - ROADMAP.md 239-242: the ordered load at 10,000 keys, about a tenth; the p99 at ten million, more than half again, rests on rows at `31ad7f1`.
  - ROADMAP.md 251-253: point reads at ten million ids, 0.53 / 0.86 / 0.92, and three times LMDB's CPU a read.
  - ROADMAP.md 262-264: scans at ten million ids, 0.71 to 0.73.
  - ROADMAP.md 265-268: mix E, 0.92, 0.98, 2.99 and 2.25, from rows at `31ad7f1`.
  - ROADMAP.md 269-272: the pass after a full rewrite over ids, 0.13 / 0.14 / 0.70, and 0.8 to 0.9 in two single reps. Your uncommitted row 20270101T153957Z reads 0.76 (rounds 0.14 to 1.93) where the text has 0.14.
  - ROADMAP.md 284-289: keys of eight values, where Supdb leads in every round; and the older rows at ten million consecutive numbers, 0.59 and 0.46.
  - ROADMAP.md 304-311: a snapshot's hold, 1.3 to 1.4, 1.0, 1.8 to 1.9, and 0.8 to 2.6.
  - ROADMAP.md 315-318: 1.04 and 1.43, by `bench cells --fixed` once README names the new rows.
  - ROADMAP.md 327-332: the small store under a limit, 0.76 and 0.46, and the long row's file name.
  - ROADMAP.md 346-351: 6.5, 2.1 and 75 times RocksDB's, and the row's file name.
  - ROADMAP.md 356-357: 'three CPU models' (two, once README is printed from the new rows).
  - ROADMAP.md 394-398: the three kills of RocksDB in the long row under 276 MiB.
  - ROADMAP.md 528-533: 0.48 to 0.69 and 0.36 to 0.56, by `bench cells --fixed`.
  - docs/measurements.md 1095-1129: the table beside FASTER, pairings of `supdb-heldinplace`. Retake it with `supdb-heldpartinplace`, the shuffled load and the updates above all, and then drop 1131-1134.
  - docs/measurements.md 1243-1251: 0.53 / 0.86 / 0.92, 0.71 / 0.73 / 0.71, the mixes, 0.13 and 0.14, and the row's file name.
  - docs/measurements.md: a section "Ten minutes of a workload" by rows2/longtab.py; docs/design.md's Amplification table.
  - README.md: the container figures, the memory figures and every printed passage.
  - ARMS.md: what faster-readcache holds at ten million keys.
  - CHANGELOG.md: the comparison with 0.1.0, by rows2/msg010.py at the final commit; its date and CITATION.cff's.
  - Figures in the source documentation with no measurement named: ReadAdvice's in src/db/modes.rs, "twelve instructions by callgrind" there,
    and the cap of Options::shared_index_slots in src/db/bounds.rs.

UNIT TESTS THAT NEED MORE FREE MEMORY THAN THEY SAY
  Each was run alone in a memory group with about 170 MB taken, and failed every time; each passes with the memory free (5356d7e75).
  Those marked * have stated their need since. A test that reads the machine's memory states none of it (Options::seal_room).
  - db::blocks::tests::a_block_the_kernel_will_not_unmap_gives_its_pages_back (its premise fails)
  - db::cipher_looks::forms_given_up_are_dropped_wherever_the_writers_operation_ends (its premise fails)
  - db::dropped_forms::a_pass_asked_to_give_up_leaves_its_bounds_walk (its premise fails)
  - db::dropped_forms::a_pass_asked_to_give_up_leaves_its_bounds_walk_under_a_cipher (its premise fails)
  - db::held_part::a_flush_answered_unsynced_waits_for_no_helper (its premise fails)
  - db::owed_slot::a_flush_ended_by_an_earlier_seals_decision_leaves_no_seal_behind (waits for ever)
  - db::platform_reading::a_landing_beside_the_open_reads_no_platform (its premise fails)
  - db::segment_walks::a_handles_snapshot_loses_the_table_that_landed_and_no_other (waits for ever)
  - db::segment_walks::a_writers_snapshot_loses_the_table_that_landed_across_a_freeze (waits for ever)
  - db::shared_table::a_first_value_past_a_block_starts_past_the_one_made_ahead (its premise fails)
  * db::shared_table::a_long_key_of_a_short_records_tag_is_asked_for_at_a_blocks_end (its premise fails)
  - db::shared_table::a_shared_index_is_sized_by_the_records_the_store_holds (its premise fails)
  - db::shared_table::the_index_for_the_writers_own_puts_is_small_until_they_fill_it (its premise fails)
  - db::snapshot_ends::an_inline_store_frees_its_replaced_states_itself (its premise fails)
  - db::snapshot_ends::forms_a_lost_landing_carried_are_counted_where_they_stay (waits for ever)
  - db::streaming_writes::a_run_of_unsynced_commits_finds_its_next_block_made (its premise fails)
  - db::table_ends::dropped_keys_are_held_to_the_number_of_the_held (its premise fails)
