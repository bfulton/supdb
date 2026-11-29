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
