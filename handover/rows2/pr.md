Release 0.2.0: the notes, the result pages of its commit, two durability and isolation modes as documented options, and the speed work they came with.

**Options**
- `SyncPolicy::Unlogged` keeps no log: a `sync` costs a `flush`, and a killed process loses what it committed since.
- `Atomicity::Write`, which `Unlogged` alone takes, shows each write by itself as its call returns and takes writes from handles on any thread. `Atomicity::Batch` stays the default. No default moves.
- `Options::shared_table_bytes` and `Options::shared_index_slots` say how much the table those writes go to holds, and how many keys.

**Engine**
- An ordered load under `SyncPolicy::Explicit` is written in pieces of 2 MiB by a thread behind the writer, where there is a second processor.
- The block cache of scans takes the records' place once the writes since the last point reads outnumber them.
- Under a log a full table's successor begins with half its index where there is a second processor.
- A close lands no flush that was answered once the seal queue has stopped. A shared table begins with the upkeep home, whoever installs it.

**Fixed** (all in `main`; those with an asterisk in 0.1.0 too)
- Commits answered `Ok` could be lost: by a power cut after a `Db::close` behind a failure that waited, under `EveryN` and `Explicit`\*; by a kill after a forked child wrote to its copy of a `Db` in the middle of an ordered load\*; and under a cipher, by an open that took a copy's segment for the store's own and removed the store's\*.
- A full disk that refused a commit of an ordered load locked the store until it was reopened\*. Under a cipher, a log file of another history, or a refused log write that could not be cut back, led to a store the next open refused.
- A commit near the memory limit waited without end for merges that a full disk refused.
- `Db::put_if` and `Db::delete_if` answered `Ok(true)` for a write that had been refused its memory, and one that answered `Err` could have been made\*.
- A `close`, a `flush` or a `settle` that met several failures told of one\*, and a `checkpoint` that was made answered another call's failure\*.
- A long scan, a `flush`, a `settle` and an upkeep pass kept every table and file replaced while they ran\*, which could get a small container killed. What a handle held over its store's close stayed until the handle was dropped\*.
- Under options `main` hides: a read by key could miss what a scan had just handed over, and a read or a `Reader::rmw` beside writers of its key, or a put whose next table was refused its memory, had no end.

**Two trades**, each in the release notes
- A process killed under `Explicit` on more than one processor can lose its last writes in order that no `sync` covered: whole commits from the end, those that end within its last `Options::wal_hold_bytes`, or every commit since the last `sync` where an earlier write was still held in memory as they began.
- Where a memory limit has no room for both the records and the scans' copies, a full rewrite is faster, and the point reads after the scans that follow it are slower until the records are read back. <LIMITED: the figures over both kinds of keys at the final commit, main and 0.1.0>

**Beside 0.1.0** (by hand, both engines in one binary at `<SHA>`; the suite holds no arm of the last release: `ROADMAP.md`, *The release before*)
- Faster: <V010_FASTER>
- Slower, each in the release notes: <V010_SLOWER: reads beside a writer that commits as fast as it can without a sync; the first scans after a full rewrite of 3M keys without a sync, beside the rewrite's own time; device bytes of a synced rewrite at 3M; 1% bursts at 3M under 1 GiB>
- Level: <V010_LEVEL>

**The suite**
- Every cell compares arms of one durability, one isolation and one memory limit, and a run refuses a pair that differs. Beside FASTER, Supdb writes a record at a time and has all of its work done where its load's clock stops, as FASTER does.
- RocksDB under a memory limit has one allocator heap. Two arms by name have it flush its memtable for scans.
- Each store a machine is hours at is two rows, by what a commit survives. A row is refused on a disk mounted to flush nothing at a sync.
- The pages name <ROWS> rows, all of `<SHA>`. <TURNED: the cells that changed side since the rows before, by rows2/turned.py>

**Checks**
- <RUN> on `<SHA>`. <SUPPORT: what else was run on that commit, and its verdict>
- `comparators.yml` on `818c70674`: <COMPARATORS>
- `scripts/raises.txt` declares <RAISES>.

<OWNERNOTE: what the owner must know before merging, or nothing>

<the attribution lines the session that opens the request is told to use>
