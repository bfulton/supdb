# Knowing where the log ends: what two designs cost a commit

HM-1 (`hostile-input.md`): damage inside the newest log reads as a torn
tail, and the commits behind it go with no error. The wal-format session's
answers look past the bad bytes for a later batch, by scanning
(`claude/supdb-pretag-wal-format`); two reviews found each version refusing
an honest store. Read with Bright on 2026-11-29, the root is that nothing
durable says how far the log reaches. Two ways to say it, priced here at
the syscall before either is built. Neither is in the engine.

- **A mark in the file's header**: the synced length, written into the
  header's sector after each sync, so it reaches the device with the next.
- **A number at the start of every 4096-byte page of the log**: the last
  commit synced when the page was written. An open walks commits until one
  fails, at commit R, then reads the headers of the pages after: one that
  names a commit past R means a synced commit is missing, and the open
  refuses; none means a torn tail. A header never names the commit written
  in its own page, so a crash's torn write claims nothing it lacks; the
  positions are fixed, so no stored byte can stand where a header does.

## The probes

A commit as the log makes it: a write at the tail of a file written ahead,
then one fdatasync. On this guest's disk (`/dev/vda`, ext4), the machine
idle.

- `python3 release/findings/wal-pages/mark_probe.py FILE vda`: the header's
  mark, arms in blocks.
- `python3 release/findings/wal-pages/page_probe.py FILE vda`: the page
  headers, arms in blocks, with the device's bytes a commit.
- `python3 release/findings/wal-pages/page_pairs.py FILE`: the page headers
  against plain, alternated commit by commit, five repetitions a size.
- `rustc -O -C target-cpu=native release/findings/wal-pages/lay.rs && ./lay`:
  the processor's cost of laying a commit's bytes around the headers.

## What they read

| a commit of | the header's mark: bytes to the device | page headers: bytes to the device | page headers: time, pair by pair | page headers: layout |
|---|---|---|---|---|
| 128 bytes | 4.3 KB to 8.4 KB | 4.4 KB to 4.4 KB | 1.000 to 1.021x | +2 ns |
| 4 KB | 4.3 KB to 8.4 KB | 8.4 KB to 8.4 KB | 1.005 to 1.027x | +4 ns |
| 128 KB | 131.5 KB to 135.6 KB | 135.6 KB to 136.2 KB | 1.023 to 1.049x | +0.3 us |

The header's mark sends one more page to the device every commit; its time
did not resolve (7 to 10% slower in one sitting, about 2% in the next). The
page headers send only their own sixteen bytes a page. Their time a commit
is level for small commits and 2 to 5% slower at 128 KB in this probe,
which makes a second write call for the tail page's header and hands the
kernel a buffer made that instant; the engine would make one write from the
buffer it keeps. A probe, not the engine: the figure that counts is a
prototype's, paired on the durable cells.


## The page headers, worked through

The design Bright chose. Every 4096-byte page of a log file begins with a
header; the frames (or, under a cipher, the sealed records) are laid
around the headers, as one stream of bytes that skips them. A header holds:

| bytes | what |
|---|---|
| 0..4 | a magic of the page header's own, so a page of zeroes is no header |
| 4..12 | `H`: the sequence below which every commit is durable, as the process that wrote the header knew it (below) |
| 12..16 | a check: CRC-32C over bytes 0..12, the file's id and the page's index, seeded by `wal_seed(id)` |

Page 0 holds the file's header first (8 bytes plain, 76 sealed) and its
page header after it; every other page holds its page header at its first
byte. The open walks the frames as it does now, to the first that fails,
the sequence it reaches being `R` (the `from` the walk ends at, after the
runs of ordered ingest `fill` takes). It then reads the headers of every
page of every log file it listed, the files past a loose boundary
included. A header whose check holds and whose `H` is past `R` (`H > R`)
says a commit below `H` was durable and is missing: the open refuses, in
words, before it removes or writes anything. None: what the walk did not
read is a torn tail, as now.

**The contract (the limit).** A commit is held against damage once a
header written after its sync returned, naming it, is on the device. A
header shares its page with the commits it speaks for, so a page lost
whole takes its header with it: under either design, damage that takes
the whole of the last page written reads as a tear, and so does a
truncation of the file. What the designs differ in is damage narrower
than a page inside the last page written:

- one header per page begun: such damage reads as a tear wherever it
  falls in that page, since its header was laid before any commit in it
  was synced -- and so does damage to the commit that began that page,
  whose first bytes lie in the page before: it was not synced when the
  header was laid. The limit is the commit that began the last page
  written and every commit after it;
- a header raised at each append: such damage is refused, except in the
  commits of the last sync and after, which no header can yet name.

### b. The invariant, and every site that advances `H`

**The invariant:** every commit below a header's `H` was on the device
when the header was laid out: a sync this process issued returned over
it, or a manifest on the device covers it. Read back is not synced, so no
read moves `H`.

`H` lives in the writer (`Wal::durable`, beside `written` and `synced`),
and is a sequence, not a length: it is compared with the walk's sequence.
It moves at these sites only, and never down within a life:

| site | `H` becomes | why it holds |
|---|---|---|
| `Db::sync_wal`, after `Wal::sync` returns `Ok` | the sequence after the last commit handed to the live file (`Wal::handed`, set by `put_out` and `write_sealed` to the batch's end, and to the last mark written where a spill writes the held batches; a rotation hands the new file the old one's) | `sync_wal` syncs, in order, the directory a rotation owes, the runs closed loose, the files closed loose and then the live file: when the last returns, every frame of every log is behind a sync. The staged batch (`batch_at..`) and the held batches a failed spill kept are not handed, so not named |
| the open, before the writer's first commit | the greater of the slot's covered sequence (`sealed`) and the greatest `H` of a header the open read that checked out (all of them at most `R`, or the open refused) | the slot's sequence is a manifest on the device; a header's `H` was true when it was written, the sync it names having returned, whether or not the header itself reached the device |
| a landing's manifest synced (`Shared::log_covered`) | not moved | `H` could take it (a manifest on the device covers it), and does not need to: the walk starts at the slot's sequence, so a covered commit is never `R` |

What does not move `H`, each a mutant the tests hold:
- a sync that failed (`keep_lost`): `synced` does not move, nor `H`;
- the open's cut of a torn tail, `set_len` and `sync_data` of the live
  file alone: the files before it that replay applied are loose
  (`loose_wals`), unsynced, so the cut's sync is not everything's;
- a run's own sync (`commit_direct`, `sync_run`): the run's commits are
  in its file, not the log's, and a run carries its own word
  (`RUN_NOTE_CHAINED`). `H` stays at the last commit the log's frames
  hold. Under a cipher a run's records are frames of the log as well
  (`log_run`), and its sync is `sync_wal`'s;
- `held_frames` off: no frame is written, `sync` is `flush`, and no page
  is begun.

### a. Each crash window, under each policy

`H` names only what a returned sync covered, and the page a write lands in
holds the bytes of that write and of writes before it. A power cut keeps
any subset of the pages no sync covered, each page whole or as it was
(the sector the repository takes as the least a cut loses). In every
window below, every header the device holds names an `H` at most the
first commit the cut can take, so `H <= R`, and the open reads what it
reads now.

| window | `Always` | `EveryN(n)` | `Explicit` (held, `wal_hold_bytes`) |
|---|---|---|---|
| a commit's write torn: some of its pages, its page headers among them, on the device | its headers name the commit before it at most (`H` is the sequence after the last synced, and the commit being written is not synced) | the same; the pages of the unsynced commits before it may be lost while a later page is kept, and every header in them names the last sync's sequence, below the first of those | a spill at the cap, a rotation's spill or the drop's: the same as `EveryN`, all of it unsynced |
| written, `fdatasync` not yet returned | the same as torn | the same | a `sync`'s spill and its sync: the same |
| `fdatasync` returned | the commit is durable and `R` passes it | the same for every commit before it | the same |
| the header raised over the tail page (case i's second design) lands without the frames, or they without it | it names the commit before the one being written | the same | the same |
| a held batch dropped unwritten as covered (`drop_covered`) | | | a gap in the file's sequences below what the manifest on the device covers; the walk starts at or past it, so it is never `R` |
| a failed sync kept (`Db::lost`) | `H` stays; the store answers nothing more until reopened | the same | the same |
| the open's cut of a torn tail, before its sync | the file still holds the torn bytes and the pages after them: the next open reads the same state and answers the same | the same | the same |

The mutant "a header names the commit being written" breaks the first row:
a torn commit at `R` under a header that names `R + 1` refuses an honest
store.

### c. Rotation

The new file's page 0 header, and every header after, names the writer's
`H`, which may lie in a file before it. The chained and loose kinds keep
their meaning: a file begun loose (`WAL_LOOSE`, `WAL_LOOSE_RUN`) may follow
a file whose tail a cut took, and the log ends there. Its headers name the
`H` of the last sync, at most the start of what the cut took, until the
first sync by policy, which syncs the loose files before the live one and
only then raises `H` (b). So a loose boundary that ended the log has no
header past it naming more than it kept, and the files after it are read
for their headers before they are removed (`wal_later`), so damage behind
a loose boundary is refused too. A gap at a chained boundary is refused as
now. `chain` and `mark_loose_run` rewrite the kind byte, inside the file's
header in page 0, not a page header. A rotation's crash windows (the new
name before its barrier, a recycled header not yet landed) are case d's
and the rows above: a name lost takes the file and its headers whole.

**Whether the headers make the kinds redundant** (Bright's question, for
the store in one file, whose log has no files of its own to carry a kind
byte in). A kind says, of the boundary at a file's start, whether a gap
there is the log's end (loose) or damage (chained). A header says, of
every commit below its `H`, that a gap there is damage. The two agree at
a rotation: a file begun chained begins with page 0 naming everything the
file before it was handed, all of it synced, so a gap at the boundary is
below `H` and refused; a file begun loose begins with page 0 naming the
last sync's sequence, at most the start of what the cut can take, so the
gap is above `H` and read as the end. Where they part is the first sync
after a loose rotation: `sync_wal` syncs the loose files and runs, then
rewrites the kind to chained before it syncs the live file, so from that
sync a gap at the boundary is refused; a header says so only once one is
laid after the sync -- the next page begun, or, raised at each append,
the next commit's -- and until then damage to the loose file's synced
tail reads as the log's end, a hole outside the contract above, since it
is not in the last page written.

The kinds can go under either design if `chain` writes a header in their
place: at the point `chain` writes the kind byte now -- after the loose
files and runs are synced, before the live file is -- the live file's
current page's header is rewritten to name what those syncs covered (the
sequence the live file began at, or the run's end), which is true then
whatever the live file's own sync does. That is one write a loose
rotation, at its first sync, under either design, beside the plain
rotation's none. For this `H` has to count a run's commits once a sync
has covered the run (`sync_wal` syncs the loose runs; the run in progress
is `sync_run`'s, and stays out of `H` until it closes), where the
prototype counts the log's frames alone. Without that rewrite, the kinds
stay for both designs.

The test that holds it: the cut matrix with damage instead of a cut. A
loose rotation, a sync, nothing after it; a byte of the loose file's
synced tail changed; the open refuses, under each design. Its mutant is
the rewrite at `chain` taken away, which reads the damage as the log's
end and opens. And the honest matrix across loose rotations and closed
runs, unchanged, every state opening.

### d. Recycled and pre-written files; the old format never recycled

- **Pre-written** (`prefill`, `extend_to`, a write's pad to its page's
  end): zeroes, whose magic fails. A pad stops at the page's end, and the
  page after is begun by the write that first enters it.
- **Recycled** (`Wal::recycle`): the last life's page headers are checked
  under its own id, and fail under the new one, which is what "tied to the
  file's life" buys; its frames fail the seed as now. A crash that leaves
  the name on the last life's file header reads as empty, as now, and its
  page headers fail as above.
- **An old-format file is never recycled into a paged one.** In an old
  file a caller's value can lie at a page's first byte, and the next id
  and the page's index are known, so a value can hold a header that checks
  out for the file it would be recycled as: a store a caller's write makes
  refuse. Paged files are safe because the writer lays every page's first
  sixteen bytes itself. A spare of an old kind is cut to nothing before it is
  taken (`Wal::recycle`, in the prototype).
- The mutant "a stale-life header counted" (the check without the id) is
  held by a test that hands the store a liar: a spare holding pages whose
  headers name an `H` past anything the new life writes. No store makes
  one (every spare is older than the life it is recycled into, so its `H`
  is below the slot's sequence), which is why the test builds it.

### e. Resume behind a torn tail

The open cuts the live file to the end of its last whole batch and syncs
it, and the writer appends there, inside the tail page. That page's header
is the last process's and true. Under one header per page begun it stays;
raised at each append, the first commit rewrites it. The pages past the
cut are gone with the cut, their headers with them. `H` starts at the
open's site of b. A crash before the cut's sync leaves the same state for
the next open (a, last row).

### f. Cipher and one-file stores

- **One file** (`Options::one_file`): the log is a file of the
  directory's own, written with no look at the store's kind
  (`put_out`'s `plain()`), so the same.
- **Cipher:** the page layer is below the records. A record is sealed
  over its stream bytes (its nonce and its offset stay the stream's, so
  `seal_into` does not change) and laid around the headers; the walk
  reads the stream back into one buffer before it opens records, as the
  plaintext is already copied into `frames`. The headers are in the clear
  with the same check. A key is not needed: a forged header can only make
  the store refuse, which damage the forger can do anyway, and a header
  erased can only make damage read as a tear, which a truncation does
  anyway. A lost first sector (the wrapped key) today reads as an empty
  log; with headers behind it naming past `R`, it is refused, which closes
  the ROADMAP item "a log's lost first sector told from damage" for a file
  of more than one page, plain and sealed.
- **The sealed read-past across a split write** (the coordinator's read of
  step 0): where the record that fails is a piece of a write sealed as
  several, the piece before it has left a cut batch at the end of
  `frames`, and the record the read-past takes is appended behind it; the
  walk reads the cut frame's length into the taken record and ends there.
  It fails safe (no batch verifies across the splice; the walk ends where
  the base's does) but does not do what its comment says. The fix, on the
  restarted branch: before the splice, `frames` and `opened.ends` are cut
  back to the end of the last whole batch, which the batches the failed
  write held cannot be anyway (every one of them is covered, the taken
  record's first batch being so); tested by a covered write sealed as
  three records with the middle one changed, and an uncovered batch
  behind it that the open applies.

### g. Checkpoints

`Db::checkpoint` writes no log: a manifest covering what the store's does
and the segments behind it (`checkpoint_fill`). The open of a checkpoint
makes its log. Nothing changes. A directory copied by hand while the
store runs is not a checkpoint, and under either design such a copy can
refuse: it can read a page before a commit lands in it and a later page
after its header names that commit. Nothing promises such a copy opens
today either (its manifest and segments are not read at one moment).

### h. The magic rule

A paged file takes new header kinds (the three, each with a bit,
`0x10 | kind`). A release from before reads them as no log's
(`wal_kind` answers none) and refuses, an error and not a misread, so by
the rule neither the magic nor `STORE_FORMAT` moves. Held to evidence: a
store the prototype left as a crash leaves it (20 durable commits, its log
of kind `0x14`), opened by 26f4c5f5's own build, is refused with
"not a supdb WAL: the header is missing or from an older format"
(`InvalidData`), its directory as found. The words say the log is from
an *older* format, of a log a newer release wrote. Whether that misleads
enough to move `STORE_FORMAT` is Bright's; moved, the refusal would name
the store's version as a newer release's before anything is read
(`check_store_format`).

Moved, it is 4 (3 is `STORE_FORMAT_ONE`) and a store kept in one file
takes a number beside it, as 3 sits beside 2; `STORE_FORMAT_OLDEST` stays
1, so every older store opens, its old-kind files read as now and never
written again: the writer begins a paged file at the open where the live
file is of an old kind, as a rotation would.

### i. One header per page begun, or one raised at each append

| | one per page begun | raised at each append |
|---|---|---|
| what damage reads as a tear (the limit) | the whole of the last page written, and any damage inside it: up to a page of synced commits, about thirty of the suite's 128-byte commits under `Always` | the whole of the last page written, and damage inside it to the commits of the last sync and after |
| writes a commit | one: the headers laid inline with the frames (the prototype copies the batch around them, `wal_lay`; a gathered write of the pieces is the copy's alternative) | two (the tail page's header, then the frames), or one from the page's start, which keeps up to a page of written bytes to send again |
| bytes to the device a commit | the same pages as now; 16 bytes a page more of the stream | the same pages: the tail page is the one the commit writes anyway |
| measured | see below | the probe above (`page_probe.py`): 1.000 to 1.021x at 128 B, 1.005 to 1.027x at 4 KB, 1.023 to 1.049x at 128 KB, pair by pair |

Recommendation: one header per page begun, unless the prototype shows the
raised header free in the engine. The limit is wider (a page's worth of
acknowledged commits under `Always`) but its writes are the plain log's.

### The replay's price, counted

Callgrind over the reopen of a log of 200,000 records of 100 bytes in
commits of a hundred, the log synced once at its end and the store left
as a crash leaves it, collected inside `Wal::replay` (the walk and the
records' apply to the table) and inside `Wal::durable_named` (the
headers' read at the open). The probe is `commitprobe/` here, built
against the engine at 6163432b and at the prototype (`--features pages`
there), and run as

    cargo build --release [--features pages]
    valgrind --tool=callgrind --collect-atstart=no \
      --toggle-collect='<supdb::db::Wal>::replay::*' \
      target/release/probe DIR vda 100 100 2000 reopen

with `--toggle-collect='<supdb::db::Wal>::durable_named'` for the second.

| | 6163432b | prototype | predicted |
|---|---|---|---|
| `replay`, instructions a record | 1,394.5 | 1,413.3: +18.8, all of it the stream's copy out of the pages (`wal_unlay`, 3,760,199), nearly all libc's `memcpy` | +5 to +7 |
| `durable_named`, instructions a record | | 1.9 | 1.5 |

The prediction missed by taking the copy at 32 bytes an instruction; under
callgrind it ran at 7.6, 537 instructions a page. The walk itself is the
same to one instruction (`replay_frames`, 31,290,711 and 31,290,712).

### The pages paired, in the engine

The prototype against itself with the pages taken away (`SUPDB_WAL_UNPAGED`,
a switch for this pricing alone, which comes out before anything lands):
one binary at `ae142443`, the two arms alternated round by round, four rounds
a sitting, the order reversed in the second sitting, each run

    [SUPDB_WAL_UNPAGED=1] bench ab --arms supdb,supdb --size 1000000 \
      --passes load,read,mixes --reps 2

The paged arm laid 40,610 page headers a run, the unpaged arm none. Paged
over unpaged, the median of the rounds:

| cell | sitting 1 | sitting 2 |
|---|---|---|
| the ordered load | 1.037 | 0.994 |
| the shuffled load | 1.000 | 1.030 |
| point reads (the control: nothing a header reaches) | 1.009 | 1.011 |
| ycsb-A | 1.035 | 1.018 |
| ycsb-F | 1.036 | 1.021 |
| device bytes a byte stored, the load | 1.000 | 1.000 |

No cell moves past the control's lean in both sittings: the one header a
page begun is not resolved here. The first pairing of it, at `e22a7bba`,
read the shuffled load at 0.925 and 0.935, and that was the prototype's
bug, not the pages' price: `Wal::recycle` read a spare's header through an
open that writes, the read failed, every spare was cut to nothing, and no
recycled log was pre-written. `strace -f -tt -T -y` over the load at a
million keys named it, the unpaged log seeking back after a padded write
about 495 times a store and the paged one 3 times; at `ae142443` the two
make the same calls, 971-981 fdatasyncs, 498-501 seeks and 1,001-1,005
writes a store, the syncs' total 1.12-1.25 s a load in both.

The probe of single durable commits (`commitprobe/`, `probe DIR vda V 1 N`
for V of 128, 16,384 and 131,072 bytes, the engine at 6163432b against the
prototype at `abda666a`, alternated in two sittings) reads the device's
bytes a commit within a few tenths of a percent at each size, with 27,
2,019 and 6,429 headers laid a run, and its latencies move by a tenth
within each binary, so they resolve nothing. Its stores never rotate, so
the bug above did not reach it.

### The two designs paired, in the engine

One binary at `949d94bd` in three modes, rotated round by round over two
sittings of three rounds, the rotation reversed in the second: the pages
taken away (U, `SUPDB_WAL_UNPAGED=1`), one header a page begun (P), and
the header raised at each append (R, `SUPDB_WAL_RAISED=1`), each run

    [mode] bench ab --arms supdb,supdb --size 1000000 \
      --passes load,read,mixes --reps 2

P and R each laid 40,607 page headers a run, U none; under `strace -f -y`
over the load at 300,000 keys, R wrote 1,200 page headers of 16 bytes
again, one beside each of the log's 1,200 fdatasyncs, and P none, both
making the same 1,212 writes. Over U, the median of the rounds:

| cell | P, sitting 1 | P, sitting 2 | R, sitting 1 | R, sitting 2 |
|---|---|---|---|---|
| the ordered load | 0.990 | 1.039 | 0.996 | 1.062 |
| the shuffled load | 1.009 | 1.030 | 1.037 | 1.039 |
| point reads (the control) | 1.034 | 0.975 | 1.059 | 0.982 |
| ycsb-A | 0.964 | 1.007 | 0.906 | 1.026 |
| ycsb-F | 0.936 | 1.040 | 0.982 | 0.997 |
| device bytes a byte stored, the load | 1.000 | 1.000 | 1.000 | 1.000 |

No cell moves past the control's lean in both sittings, for either design:
neither is resolved here, and R is not resolved from P. The single-commit
probe in each mode (`probe DIR vda V 1 N`, V of 128, 16,384 and 131,072)
reads the device's bytes a commit within a tenth of a percent across the
three modes at each size, and its latencies, which move by a tenth within
a mode, resolve nothing.

What the raise costs a durable commit, counted by the coordinator at
`949d94bd` with the single-commit probe (`probe DIR vda 128 1 3000`, one
fdatasync a commit): under `strace -c` both designs make 3,004 writes and
3,002 fdatasyncs, and R adds 3,000 `pwrite64` to P's 11, one 16-byte
header a commit; under callgrind `Wal::raise` is 61,906 instructions under
P and 586,541 under R, 175 a commit more on a commit of about 12,000. Six
rounds of P, R and U put the median commit at 279 to 318 us under P, 277
to 318 under R and 297 to 335 under U, R over P from 0.969 to 1.060 round
by round: unresolved. Outside the engine
(`release/findings/wal-pages/raise.rs`, `rustc -O raise.rs && ./raise FILE
176 200 12`) a 16-byte write into a page the cache holds is 1.2 to 1.5 us
of CPU a call, which reads here at 1.19 to 1.24 over five runs; the
probe's arms, the commit alone, with the header written after it, and
written in one write from the page's start, move by -20% to +10% of wall
run to run against one another, and resolve nothing.

What the designs leave, from the damage test above (`damage_matrix`, plain,
38,783 bytes, one bit of each changed): one header a page begun refuses
34,967 and reads 3,656 short, the commit that began the last page and
those after it; raised at each append, it refuses 38,278 and reads 345
short, the last commit's alone, headers naming to 1,407 of 1,420 where
the other names to 1,286. The cut matrix opens every state under both.
Bright chose R on 2026-11-29 ("Try R"), on the count above: one 16-byte
write a sync, about 1.4 us of CPU on a durable commit of about 300 us, and
no byte more to the device.

### The tests that hold it

In `tests/durable.rs`, at the prototype:

- `every_honest_power_cut_of_a_paged_log_opens_under_{always,every_n,
  explicit,a_cipher}`: the cut matrix. From the store's writes and its
  traced syncs, two cuts a step (before its syncs and after), every state
  a power cut may leave of each log file: what a returned sync covered
  kept, every page past it any of its versions since that sync or zeroes
  (enumerated where a cut's space is 64 or fewer, drawn by a named seed
  otherwise), and the last page with two versions torn at each sector
  against zeroes and its oldest version; across seals, rotations,
  recycled files and a resume after a kill. Every state opens and holds
  every commit acknowledged by the cut, and of the rest a prefix: 2,870
  to 5,220 states a run, 616 to 1,540 of them torn. Its mutant (a header
  naming the commit being written) refuses in all four.
- `damage_to_a_paged_log_is_refused_where_a_header_names_it`, plain, in
  one file and under a cipher: each byte of a synced log of four pages
  and more, a bit changed. Plain, of 38,783 bytes: 34,967 refused, 160
  read whole (the headers' own bytes, which fail their check), 3,656 read
  short, every one of those reaching every sequence a header names (the
  limit, asserted). Its mutant (the open ignoring the headers) reads a
  changed byte 24 short to sequence 0 behind a header naming 1,286.
- `a_spare_from_another_life_names_nothing_in_the_log_it_becomes`: a
  spare holding another store's paged log, naming sequences to 7,425, is
  recycled and written into a page; the store opens with every commit.
  Its mutants (the check not tied to the file's id; a header counted
  without its check) refuse, and so does the recycle bug's (the spare's
  header read through an open that writes), at the premise that the
  recycled log kept the spare's pages.

### The landing, on the raised header

Built on R, the coordinator's recommendation to Bright, while his choice
stands open: a change of mind is a revert. Both pricing switches are out,
and the header begun with each page is no longer a mode: every log file a
store begins is paged, and the header of the page a write begins in is
raised after the write where what it names has moved (`Wal::raise`).

- **A raised header torn.** The rewrite is the first sixteen bytes of a
  write from the page's start whose bytes up to the file's old end are the
  ones already there, so the only sector it changes before the old end is
  the page's first, and a power cut leaves that sector as it was (the old
  header, naming less, every commit below which was synced), as written
  (the new one, naming the commits synced before the write), or as
  neither (bytes that fail the header's check, which name nothing). The
  cut matrix holds all three for the last written page of every file at
  every cut (`TEAR_OLD_FIRST`, the first sector of the page's oldest
  version over the rest of its newest, and `TEAR_HEADER_NOISE`, the
  newest with its header's bytes changed), beside the tears at each
  sector, and the open opens each with every acknowledged commit. Its
  mutant, a raised header naming what the file was handed rather than
  what a sync covered, refuses in all four runs.
- **The raise rides the commit's own write.** Where the header names
  less, the commit's write begins at the page's start: the header, the
  page's bytes as the log keeps them (`Wal::tail`), and the commit's, one
  `pwritev` (`Wal::ride`). Priced against the header's second write at
  `99a42074` (T) with the riding write at `116fb51f` (R), two binaries
  alternated round by round over two sittings of three rounds, the order
  reversed in the second, each run

      bench ab --arms supdb,supdb --size 1000000 --passes load,read,mixes --reps 2

  R over T, the median of the rounds, sitting 1 and sitting 2: the ordered
  load 1.020 and 0.969, the shuffled load 1.033 and 0.978, point reads
  (the control) 1.017 and 0.984, ycsb-A 1.024 and 0.990, ycsb-B 1.005 and
  1.066, ycsb-C 0.984 and 0.953, ycsb-D 0.985 and 0.985, ycsb-E 0.994 and
  1.002, ycsb-F 0.984 and 1.007; device bytes a byte stored 1.000 and
  1.000, and 40,607 page headers laid a run in both. No cell moves past
  the control's lean in both sittings. The commit probe
  (`probe DIR vda V 1 N`, V of 128, 16,384 and 131,072, after each round)
  reads the device's bytes a commit the same within the spread of its
  runs (8,430 to 8,724, 36,307 to 36,880, 139,899) and its latencies cross.
  Under `strace -f -c` at `probe DIR vda 128 1 3000` the riding write
  makes 3,000 `pwritev`, 11 `pwrite64` and 4 `write`, 3,015 writes, the
  plain log's count, where the second write makes 6,015; 3,002 fdatasyncs
  in both. Under callgrind over the same probe, `Wal::put_out` with what it
  calls is 1,510,016 instructions under T, `Wal::raise`'s 569,558 among
  them, and 1,652,335 under R, about 47 a commit more, of which keeping
  the page (`Wal::keep_tail`, the commit's bytes copied) is 93 and the
  16-byte write's 190 are gone; the program, 36,915,792 and 36,891,234.
  The slices of a positioned write are held on the stack now
  (`pwritev_loop`), where their vector's allocation had been 133
  instructions a riding write. So R lands riding: one write a commit, the
  header's rewrite inside it, as the cut matrix holds it, since its
  bytes before the file's old end are the bytes there but the header's.
- **The open's run pre-pass.** Where runs of ordered ingest stand, the
  open's walk takes each into a piece as it reaches it, before the replay
  that holds the headers to the log's end; so the headers are held first
  now by the same walk touching nothing (`Db::log_named_past_runs`), and a
  refusal leaves the directory as found
  (`damage_a_header_names_is_refused_before_a_run_standing_is_taken`;
  with the check taken away the refused open has made the run's segment,
  index, range and manifest slot and removed its file).
- **The kinds stay** for the tag; their removal is the store in one
  file's (`ROADMAP.md`, first item), with what it needs.
- **An old-kind file** (a store from before the paged log) is read as it
  was and appended to in its own layout; a spare of the old kind is cut to
  nothing before it is recycled. `STORE_FORMAT` does not move: no release
  has been tagged.
