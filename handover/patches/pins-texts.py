# The proposed texts, each old one held to the file as it stands.
import sys
R='/home/user/supdb/'
T=[
('CHANGELOG.md',
"""- A store with default options that is written over in random order beside scans
  seldom outgrows a container of about three times what its records take. In a
  smaller one the kernel can still kill it.""",
"""- A store with default options that is written over in random order beside
  scans, of a few hundred keys or of the whole store, seldom outgrows a
  container of about three times what its records take. In a smaller one the
  kernel can still kill it."""),
('docs/design.md',
"""Neither waits for the other: a
pin holds memory alone, a snapshot's nothing published after it. Only a cipher's
cache waits for readers, before it frees plaintext it lent.""",
"""Neither waits for the other: a
pin holds memory alone. A snapshot's, a cursor's and a long scan's hold nothing
published after them, but for a bounded part of the block cache a long scan
walks. Only a cipher's cache waits for readers, before it frees plaintext it
lent."""),
('ROADMAP.md',
"""- **A kill beside a rewrite, with no owner.** Under a 256 MiB bound one
  run in twenty-eight of three million keys is killed in `beside-rewrite`,
  the group's anonymous memory going from 83 to 252 MB in 0.58 s (`sh
  bench/scripts/ooc.sh 268435456 --arms supdb --top 3000000 --bottom
  3000000 --reps 1` at `bfec7abd5`). No segment writer held a byte of
  records or blocks there, over the 328 outputs of one run that finished.
  The pass alone is not killed, in twenty-five runs. The kill at thirty
  million keys under 332 MiB (*The bounded figure across what it turns
  on*) is in the same pass. Candidates: the tables standing frozen; the
  cached blocks an upkeep pass copies under a reader's pin, counted once it
  publishes. Done when the owner is named by count and fifty runs in a row
  end.""",
"""- **A kill beside a rewrite, to be counted again.** Under a 256 MiB bound one
  run in twenty-eight of three million keys was killed in `beside-rewrite`,
  the group's anonymous memory going from 83 to 252 MB in 0.58 s (`sh
  bench/scripts/ooc.sh 268435456 --arms supdb --top 3000000 --bottom
  3000000 --reps 1` at `bfec7abd5`). No segment writer held a byte of
  records or blocks there, over the 328 outputs of one run that finished.
  The pass alone was not killed, in twenty-five runs. The kill at thirty
  million keys under 332 MiB (*The bounded figure across what it turns
  on*) is in the same pass. The thread that builds blocks ahead kept every
  table the writer replaced while it built, a long scan did while it ran, and
  an upkeep pass did while it made a handle's table. Since COMMIT the first two
  keep none, and the pass gives up within 64 keys of being asked to: of
  `bench/examples/beside_scans.rs passes 300000 10 0 DIR 1000 2 0 0` under 192
  MiB nine runs of twelve were killed at `7762c564f` and none of twelve at
  COMMIT. The command above has not been run since. Another candidate is the
  cached blocks an upkeep pass copies under a reader's pin, counted once it
  publishes. Done when fifty runs of it in a row end."""),
('ROADMAP.md',
"""and a scan
  whose callback is slow keeps every state replaced while it runs. Done when a
  replaced state with no forms holds no slots for them.""",
"""and a scan
  of few keys whose callback is slow, or a `read_all`, keeps every state
  replaced while it runs. Done when a replaced state with no forms holds no
  slots for them."""),
('ROADMAP.md',
"""  What a caller's pin holds of the tables replaced is left out of the next
  tables' room (`Standing::replaced`), so beside a scan that stands long the
  tables are cut at the floor of 1 MiB, the pieces pile up, the scan over them
  is longer and holds more, and a commit waits on the seals: with 128 MiB stated
  and no limit on the group the longest was 2.4 to 11.0 s over six runs, past 3
  s in five (`bench/examples/beside_scans.rs load 3000000 3 128 DIR`, at
  `f41445e5b`). In the second load below, with 128 stated, all
  130 commits""",
"""  What a caller's pin holds of the tables replaced is left out of the next
  tables' room (`Standing::replaced`). Beside a scan that stood long the tables
  were cut at the floor of 1 MiB, the pieces piled up, the scan over them was
  longer and held more, and a commit waited on the seals: with 128 MiB stated
  and no limit on the group the longest was 2.4 to 11.0 s over six runs, past 3
  s in five (`bench/examples/beside_scans.rs load 3000000 3 128 DIR`, at
  `f41445e5b`). Over six runs each it was 0.48 to 0.71 s at `7762c564f`, and
  0.42 to 0.79 at COMMIT, where a long scan's pin holds the tables that stood as
  it began and none made since (`Reader::scan_ends`). In the second load below,
  with 128 stated, all
  130 commits"""),
('docs/measurements.md',
"""with 128 MiB, at `bab8981e4`. It does move the work: the writer commits 1.65
times as fast, and the scans run at 0.42 of the rate.
""",
"""with 128 MiB, at `bab8981e4`. It does move the work: the writer commits 1.65
times as fast, and the scans run at 0.42 of the rate.

Three hundred thousand of the same keys, some 35 MB of records, written ten
times over at full speed, a commit a thousand, beside two handles that scan
without a rest, nothing stated, at COMMIT:

| Group | Options | Keys a scan | Runs | Killed | Peak, MiB | Commits/s | Longest commit, s |
|---|---|---|---|---|---|---|---|
| 192 MiB | `passes 300000 10 0 DIR 1000 2 0 0` | 500 | 12 | 0 | 151 (145-164) | 163 (130-180) | 0.234 (0.104-0.337) |
| 192 MiB | `load 300000 10 0 DIR` | 200,000 | 12 | 0 | 158 (152-179) | 126 (101-165) | 0.402 (0.274-0.704) |
| 128 MiB | `load 300000 10 0 DIR` | 200,000 | 12 | 1 | 111 (104-121) | 142 (99-199) | 0.429 (0.299-0.872) |

Of what the writer replaces, a scan long by its limit keeps what stood as it
began, and a bounded part of the block cache, however long it takes
(`Reader::scan`).
"""),
]
ok=True
for f,old,new in T:
    s=open(R+f).read(); n=s.count(old)
    wide=[l for l in new.split("\n") if len(l)>80]
    print(f, "found", n, "wide", wide)
    ok&= n==1
sys.exit(not ok)
