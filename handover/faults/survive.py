"""survive.py NN GROUP SHA: the message that has machine NN judge the planted faults of GROUP that no test named for them saw, at commit SHA:
each is shown to change nothing a program can see, or to be seen by a test that was not named for it, or is given a test."""
import sys
nn, group, SHA = sys.argv[1:4]
assert len(SHA) == 40
GROUPS = {
    'close': ('what a close answers (`Db::close_step`, src/db/db_seams.rs)', [898, 1142, 1144, 1145, 1148, 1149, 1150]),
    'readers': ("the readers' pins and marks, the walk of the pins, and the count of writes since a point read", [1130, 1136, 1155, 1157, 1175, 1176, 1007, 505]),
    'answers': ('what a refused commit does besides, and which refusal a write answers', [1180, 1181, 1182, 1185, 1187, 1117, 838, 836, 837, 1107, 1139, 1003]),
    'room': ('the room a refused run asks for before its close (`run_close_asks`, `run_close_writes`, `seals_land`, `vault::room_for`, `vault::takes_links`)',
             [808, 810, 849, 853, 861, 872, 906, 1191, 876, 878, 879, 902, 904, 905]),
    'run': ("a run's commit that the device refuses (`run_commit_failed`, `run_batch_stays`, `unwrite_run_batch`, `run_failed`, `leave_direct`)",
            [824, 829, 831, 833, 834, 864, 881, 883, 1005, 806, 819]),
    'seal': ('the seal and the writes behind a refused run (`held_run_closed`, `run_waits`, `seal_live`, `NotFresh`)', [814, 835, 842, 882, 884, 885, 889, 891, 892, 893, 895]),
}
what, nums = GROUPS[group]
PARENT = 'session_01YFNoe1uFkw725kjpcxuR2F'
print(f"""You are machine {nn} again. This job is one of judgement: of the 273 small faults planted in the engine of bfulton/supdb, each behind a switch, {len(nums)} that touch {what} were seen by no test named for them: {' '.join(map(str, nums))}. For each of these you find out why, and where the fault changes anything a program using the store could see, you write the test that sees it. Nothing of the engine is changed, no pull request is made. About an hour and a half; hand in what there is then. Read CLAUDE.md first, its rules on tests above all ("Tests", near the end), since your tests go into the repository.

1. In /home/user/supdb (the tree clean): `git fetch origin claude/clever-euler-xj90tz` and `git switch --detach {SHA}`. `df -h /` must show 15 GB free or more.
2. Build the planted tree as your last job did: `rm -rf /tmp/faults/tools /tmp/faults/out /tmp/faults/progress; mkdir -p /tmp/faults && cp -r handover/faults /tmp/faults/tools`, then, detached, `. /root/.cargo/env; export LIBCLANG_PATH=/usr/lib/llvm-18/lib; W=/tmp/faults setsid nohup bash /tmp/faults/tools/go.sh {SHA} 1/900 > /tmp/faults/log 2>&1 &` (part 1/900 builds everything, about 13 minutes, and runs one fault). Meanwhile read.
3. `python3 -I handover/faults/show.py {' '.join(map(str, nums))}` prints what each switch changes and the tests already named for it. A program of /tmp/faults/tree run with ZZ_MUT=N in its environment has fault N; with none it is the engine as it stands. `python3 -I /tmp/faults/tools/run.py /tmp/faults/tree -j 3 -t 150 LIST.py -- N` runs the tests named in LIST for N (W=/tmp/faults set).
4. Judge each fault, in this order.
   a. Read the code around it, in the clean checkout, until you can say in which state of the store the line makes a difference, and what a program would see then: an answer, a value read, a file left or lost after a crash, a wait, memory or disk that grows.
   b. `same`: nothing a program could see differs, in any state the code can reach. The proof names the lines that make it so. Say then whether the line could go altogether, and what it costs to keep. "I found no way" is no proof.
   c. `named`: a test that exists sees it. Look for one by what it tests, and run whole programs with the switch on where you suspect one (`power`, `share`, `durable`, `lock`, the unit tests `supdb`), each with a TMPDIR of its own. Give PROGRAM:TEST and what it said.
   d. `test`: you write one, or a case or an assertion more in one that stands, which is better where it is a line or two. Write it in /tmp/faults/tree, in tests/*.rs or src/db/tests/*.rs, beside the tests of the same subject and with the helpers and the fault layer (`tests/cutfs`) they use; building an integration program again there takes a minute, the unit tests seven.
   Each new or changed test passes with no switch, 20 runs of 20 with four at once, and fails with the switch on by an assertion that names what is wrong: no run that hangs under the fault, and no sleep a test waits by. Its premise is asserted. It is formatted by the repository's rustfmt and builds with no warning. Its comment says what the engine must do, in the plain words of the comments around it, and nothing of faults, switches or this job.
   If the engine as it stands turns out to do something wrong on the way, write the test that shows it, with no switch on, and say so at the top of your answer. Do not repair it.
5. On your branch claude/final2-row-{nn} (`git fetch origin claude/final2-row-{nn} && git switch -C claude/final2-row-{nn} origin/claude/final2-row-{nn}`), make the folder handover-survivors/ with: verdicts.md (a heading for each number: `same`, `named` or `test`, the proof or the test, and the output with the switch on and without), and tests.patch (`git -C /tmp/faults/tree diff {SHA} -- tests src/db/tests`, which has to apply to {SHA} by `git apply --check`, and holds none of the planted lines; a new file is in it only after `git add -N`). Commit ("Faults no test saw, {group}, machine {nn}"), push to that branch and no other (never by force). Then `git worktree remove --force /tmp/faults/tree`.
6. Tell the session {PARENT} with the send_message tool of claude-code-remote: "survivors {nn} {group} ALLDONE: commit <hash>", then a line for each number with its verdict in a few words, and anything wrong with the engine first. Then end.""")
