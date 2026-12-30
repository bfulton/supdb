//! A differential fuzz of the engine against a model.
//!
//! A seed draws a configuration (tiny seals and partitions, inline limits,
//! the upkeep and the segment work inline or on threads, the sync policy,
//! the block cache) and a pool of keys, then drives two stores of that
//! configuration through the same random operations while a model of keys
//! and values says what every read must answer: appends, runs of values,
//! deletes and puts, seals, flushes and settles, ordered bursts that become
//! direct runs with commit markers, claimed handles at `Latest` and at a
//! `Snapshot`, clean closes and crashes with the reopen. `z` is the store
//! the handles read through and `r` its twin, so a failure that depends on
//! a schedule has two chances in a seed; the checks name the store.
//!
//! The answers are held to the model through the writer, through fresh and
//! claimed handles, at their latest and at their snapshots, by count, and
//! by a raw scan of the whole store, whose
//! keys must come in order with each key's values together; and the whole
//! store a page at a time (`Reader::scan_page`), every page but the last
//! handing over its limit of keys that hold a value, wherever the deletes
//! stand -- a range whose pages never met a deleted key's record unsealed,
//! in a piece, and in a partition under its delete fails. Beside them, by a
//! generator of its own (`Beside`), a seed holds a cursor open across the
//! steps after it, whose every value is of the state it was made at, and a
//! handle that reads the staged batch (`Isolation::Dirty`); applies and
//! aborts transactions whose own reads are held to the model with their
//! writes over it; and opens checkpoints of `z` and scans them. A range of
//! its own (`early_range`) makes many small stores whose first flush is
//! answered ahead of its segments' syncs, and reads each at once. A failure
//! names its seed, the step it was found at and the configuration, and one
//! seed is rerun alone:
//!
//! ```text
//! ZFUZZ_FROM=36 ZFUZZ_TO=37 cargo test --profile checked --test fuzz \
//!     fuzz_range -- --exact --nocapture
//! ```
//!
//! A long range is one process per seed, each in a `TMPDIR` of its own and
//! under a timeout, so that a hang is a result and not a stall.
//!
//! A seed keeps a record of what it did (`Log`): every write with its step,
//! whether a commit took it into the model or a crash dropped it, and every
//! commit, seal, flush, settle, burst, check, close, crash and reopen, each
//! with both stores' counts of seals, merges, promotions, manifests, runs
//! and levels at that moment. A wrong answer for a key prints, beside the
//! failure line, the values got and wanted in hex, the earlier write each
//! wrong value equals -- an older value of the key, another key's, or none
//! -- the store's sources for the key (`Reader::debug_key`) in full, and the
//! key's history from that record (`DETAIL`, `SOURCES` and `HISTORY` lines).
//! A failure that comes once in a long run is read from those: the record
//! is a function of the draws, so a rerun of the seed gives it back whole
//! where it does not give back the schedule that failed.
//!
//! Knobs, all environment variables:
//!
//! - `ZFUZZ_FROM`, `ZFUZZ_TO`: the seeds, half open. The default is a few
//!   seeds that run in seconds.
//! - `ZFUZZ_SEEDS`: a comma separated list of seeds in place of the range.
//!   What a range has to have reached, below, is asked of one as long as
//!   the gate's (`GATE_SEEDS`) and of no shorter one, so a failing seed runs
//!   again alone; three counts that any few seeds reach are asked from the
//!   default's length on.
//! - `ZFUZZ_KEYCHECK=1`: the `z` store checks its key sections as they are
//!   read (`KeyCheck::AtFirstRead`), where `r` checks them at its open; a
//!   range whose reopens left no segment's checks to its reads fails, and
//!   under `ZFUZZ_CIPHER`, whose envelopes are checked as they are read,
//!   one whose reopens left any.
//! - `ZFUZZ_PIN_CFG=n`: every seed runs seed `n`'s configuration (its
//!   `StrideSteer` with it) and draws its own operations, the ones that
//!   follow its own configuration's draws, so that a range is that many
//!   schedules of one failing shape; the pinned seed itself runs as it
//!   does unpinned. Unset, no seed's draws move. A failure line names the
//!   pin.
//! - `ZFUZZ_HISTORY=<hex key>`: print the key's history at the seed's end,
//!   passed or failed (`ZFUZZ_HISTORY=` for the empty key).
//! - `ZFUZZ_CACHE`: `1` turns the block cache on for the one seed in five
//!   that asks for it, `all` for every seed, and `off` for none while
//!   drawing as `1` does, so that a seed that failed under `1` or `all`
//!   reruns as the same configuration and the same operations with the
//!   cache off. Unset, no seed has the cache and the draw is not made, so a
//!   seed's other choices are not those it makes under the three.
//! - `ZFUZZ_OPTVARY=1`: a seed turns compaction, promotion or the
//!   compact form's block cursor off, each with a chance of 15%; draws the
//!   options no other knob varies (`More`); and holds its log in
//!   the process in a quarter of the seeds (`SyncPolicy::Explicit`,
//!   `Cfg::hold_small`), dropped at half its reopens and closed at the
//!   rest; and in half of those builds no frames (`Cfg::held_frames`),
//!   closed at every reopen;
//!   and in a quarter of the seeds that hold their log overwrites a put's
//!   value of the put's length where it lies on the `z` store
//!   (`Cfg::in_place`), its handles claimed only with nothing staged where
//!   the log builds frames, and the seed one that shares where it builds none.
//! - `ZFUZZ_SHARE`: `1`, handles write in the seeds whose log is held
//!   with no frames, where both stores share their live table on demand
//!   (`Options::share_on_write`, the engine's); `all`, every seed holds
//!   its log so, a flag over its draws, and a quarter of them overwrite
//!   puts on `z` (`Cfg::in_place`), whose writer asks for the shared table
//!   itself, every handle dropped now and then so that it alone does, a range
//!   none of whose stores did so failing. In those seeds a handle on each
//!   store is claimed
//!   and dropped again by a generator of the knob's own, and while one is
//!   held some steps write through it -- a put of one length, which
//!   overwrites where it lies, a put, an append or a delete -- each
//!   committed as it is made, asking the writer's commit wherever the
//!   table refuses it. So the stores go to the shared table and back many
//!   times a seed, under everything else the seed does. Held handles go
//!   idle and back by a generator of their own, writing nothing while
//!   idle, and both between a drop and the next claim and beside handles
//!   alive and idle the scans close the table no handle has written since
//!   the scan before (`Reader::leave_idle`), a range whose seeds with the
//!   block cache saw no close, or none beside idle handles, failing. No
//!   snapshot is
//!   taken over a shared live table, which isolates no read from a write.
//!   No draw of the seed's own moves.
//! - `ZFUZZ_ROLLBACK=1`: at some steps what is staged is dropped, by a
//!   generator of the knob's own so that no draw of the seed's moves: by
//!   `Db::rollback`; by a commit whose log write is made to fail on each
//!   store (`Db::fail_next_wal_write`), which answers `Err` and commits
//!   nothing where the batch went to the log and `Ok` where it went to a
//!   run of ordered ingest or stayed held, the two stores brought to one
//!   answer after it; and by a commit of a batch with a write the store
//!   refuses for its size. The model takes none of a dropped batch, and
//!   the stores are read against it there through the writers and the
//!   handles, a batch that overwrote a committed value in place among
//!   them. Not in a seed whose handles write, whose shared table
//!   stages nothing. Under `ZFUZZ_CIPHER` as under any other
//!   mode. A range in which no batch was dropped out of a table, or one
//!   of the three ways never came, fails. And at some steps, by a
//!   generator of its own, a step of the segment work fails on both
//!   stores -- a seal's fsync, its directory's, its landing, a manifest
//!   slot's fdatasync -- and is answered as its kind is, the stores synced
//!   and reopened, and read against the model (`seal_step`), where the
//!   held log builds no frames the model taken back to the flush ahead of
//!   the failure -- for a slot's, in a store whose slot that failed was
//!   another publish's than the batch's seal, which is then committed
//!   again on that store alone. A range of the gate's length in
//!   which a kind never failed and was answered fails.
//! - `ZFUZZ_SHAPES`: the key shapes a seed may draw from, as indexes from 0
//!   to 9 separated by commas.
//! - `ZFUZZ_SETTLEBUILDS=1`: the `z` store's commits near reads file their
//!   batches and build the blocks they filed into, under a small cache
//!   budget (`Options::forms_settle_every`, `forms_settle_builds`).
//! - `ZFUZZ_FORMSOFF=1`, with `ZFUZZ_ZPAGES`: the `z` store's handles give
//!   their block forms up for the merge path and take them back every few
//!   scans (`Options::scan_forms_off_unreused`), a flag and not a draw.
//! - `ZFUZZ_KEEPONE=1`: both stores keep one table, and a byte's worth, for
//!   the upkeep's look (`Options::upkeep_keep_bytes`), so that a look a
//!   table behind and a pass with a table landed under its pin give the
//!   forms up and the store reads as far from
//!   reads until its next scan; a flag and not a draw.
//! - `ZFUZZ_AUTOCACHE=1`: both stores' caches budget themselves at 64 KB
//!   (`Options::scan_cache_auto_bytes`), so the budget binds part way
//!   through most seeds with the cache on; a flag and not a draw.
//! - `ZFUZZ_MERGEPAR=n`: both stores run up to `n` partition merges at
//!   once over disjoint ranges (`Options::merge_parallel`); a flag and not
//!   a draw.
//! - `ZFUZZ_ONEFILE=1`: the `z` store is kept in one file
//!   (`Options::one_file`) while `r` is a store of files over the same
//!   writes: its segments, their indexes and its form files extents of a
//!   data file whose room is written over as merges retire them, so a
//!   read of room given away too soon, or a slot naming room since
//!   written over, is a difference from `r` or a store refused. The
//!   concurrent range's one store is kept so too. A flag and not a draw;
//!   a range in which no store kept a file in its data file fails. With
//!   `ZFUZZ_CIPHER` the files there are the store's envelopes, a crash a
//!   store whose memory files are gone and whose data file holds what a
//!   manifest listed and what its dead threads were writing.
//! - `ZFUZZ_CIPHERCACHE=n`, with `ZFUZZ_CIPHER`: the `z` store's cache of
//!   plaintext is `n` bytes (`StoreCipher::cache_bytes`), which for a small
//!   `n` is a store that does not fit it.
//! - `ZFUZZ_CIPHER=1`: the `z` store is kept under a cipher
//!   (`Encryption::Cipher`) and `r` in the clear, so a store whose files are in
//!   memory and whose directory is sealed is read against the model and
//!   against a plain store over the same writes, across closes and crashes.
//!   `fuzz_range_under_a_cipher` is the range run so with nothing set, and
//!   the variable is for the other tests and for a range run by hand.
//! - `ZFUZZ_SYNCVARY=1`: a seed draws its sync policy from four --
//!   `Always`, and `EveryN` of one, of eight and of `u32::MAX`, which
//!   is due never -- where it draws from the first and the third alone,
//!   and a crash under `EveryN` follows a `sync` of both stores, which
//!   promises what a crash keeps, where under `EveryN` it is otherwise a
//!   close. The draw is one more in the seed's stream, so every seed's
//!   operations differ from the same seed's without the variable: a
//!   failure under it is attributed by running the seed with it on the
//!   commit before, never by reading the policy's name.
//! - `ZFUZZ_CENSUS=1`: a store whose form is not forced runs no controller
//!   and reads as out of core from its open on (the census gate, set
//!   through the test's seam, which a controller's tick would write over),
//!   so the paths a store takes there over the raw form -- the asks ahead
//!   of a settle and a build, the partitions' ordered-index heads held in
//!   anonymous memory (`Options::heads_owned`) -- are read against the
//!   model; the summary counts the copies made and given back.
//! - `ZFUZZ_HEADSFLIP=1`, with `ZFUZZ_ZPAGES`: the forced store's gate is
//!   moved between the form's and the census every few dozen steps, so
//!   its partitions' heads are copied where the raw form serves and given
//!   back where the files do, over and over under the reads, the handles'
//!   snapshots, the seals and the merges; `concurrent_range` runs its
//!   store forced under it and flips beside its reader threads, each of
//!   which may hold a copy's address when the copy is given up.
//! - `ZFUZZ_STRIDE=1`, with `ZFUZZ_ZPAGES`: the `z` store asks every build
//!   of a form file for the stride form (`Options::zpages_stride`
//!   `Forced`), trusting its own builds in some seeds and not in others
//!   (`zpages_stride_trust_built`), and the seed's keys and values are
//!   steered so that partitions qualify for it and decline it
//!   (`StrideSteer`); the summary counts the stride builds, the files, the
//!   reads they served and the declines by reason. A seed whose form files
//!   failed -- a read fallen back, an attach refused, a build failed, a
//!   page found damaged -- fails, since the raw form answers in their place
//!   and the model sees nothing wrong; and a range in which the stride form
//!   served no read fails, since a steer that reaches no partition is a run
//!   that tested nothing. `concurrent_range` runs its store
//!   forced with the stride form under it, its keys one run of numbers at
//!   one width, each written once before the readers start and put again,
//!   never appended or deleted, with a value of one width that says how many
//!   times it was put, so that its partitions qualify through every merge;
//!   a range whose stride files answered no read fails there too.
//! - `ZFUZZ_SPARSE=1`, with `ZFUZZ_ZPAGES` and `ZFUZZ_STRIDE`: the `z`
//!   store's stride form takes a partition whose keys are numbers with
//!   gaps between them (`Options::zpages_stride_sparse`), so that what the
//!   steer made a partition decline for its holes -- a delete, a number
//!   taken out of the pool -- makes it a sparse file, read by a search of
//!   its keys' numbers, and the seals and merges rewrite partitions
//!   between the form that holds no number, the sparse one and the block
//!   form as the holes come and are filled. Nothing is drawn for it: in
//!   the seeds whose decimal field is sixteen digits or fewer and whose
//!   value width is odd the keys are hex digits, of the case the seed's
//!   trust says, and in the seeds with no number taken out and a field to
//!   spare the pool is numbers scattered over the field, as ids are, not
//!   one run of them. The summary counts the sparse builds, and a range
//!   with none fails.
//! - `ZFUZZ_CONVERT=1`, with `ZFUZZ_ZPAGES` and `ZFUZZ_STRIDE`: every few
//!   dozen steps a partition a form file serves is asked to move to its
//!   other form (`Db::zpages_convert_ask`) -- a stride file's to the block
//!   form by a build beside the reads, and back by a build that asks for
//!   the stride form alone where the partition kept no reason against it
//!   -- so that a store in two forms, its partitions changing
//!   form under the reads, the handles' snapshots, the seals and the
//!   merges, is read against the model; the summary counts the moves each
//!   way, and a range in which none went out of the stride form fails.
//!   `concurrent_range` asks beside its reader threads, each of which may
//!   be in the form file a swap replaces.
//! - `ZFUZZ_POWER`: on Linux a seed's crash is a power cut through the
//!   tests' file layer (`tests/cutfs`), unless this is `0`: a cut armed at
//!   a drawn step of the layer's count past each reopen, taken there or at
//!   the crash, whichever comes first, and the stores' directories laid as
//!   what their syncs covered, dropped or torn by the cuts' own draw, in
//!   half of the crashes and in every one after a cut already taken, under
//!   every policy. Each store reopens to a state of the model from the one
//!   a returned commit, sync, flush or close promised before the cut on,
//!   and the one that reopened shorter is brought to the other's by a
//!   batch. The summary counts the cuts, those laid torn and those that
//!   lost a commit, and a range of the gate's length with none of one of
//!   them fails. No draw of the seed's own moves.
//! - `ZFUZZ_NOPUT=1`, `ZFUZZ_NOBURST=1`: no puts, or no ordered bursts.
//! - `ZFUZZ_VERBOSE=1`: print each seed's configuration, and at its end a
//!   hash of its record's writes and events, which the draws alone decide,
//!   so that two builds' streams are compared seed by seed.
//!   `ZFUZZ_TRACE=1`: print each event as it is reached, for the last line
//!   of a hang.
//! - `ZFUZZ_SCANEVERY=1`: scan the whole store through the writer after
//!   every step that leaves nothing staged, so a scan that goes wrong is
//!   caught at the step it does and not at the next full check; a
//!   mismatch names the first key that differs and the writer's every
//!   source for it (`Reader::debug_key`).
//! - `ZFUZZ_OPS` (4000): the writer's steps in `concurrent_range`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use supdb::db::SlotWrite;
use supdb::{Db, Options, Reader, SyncPolicy, Upkeep};

mod common;
#[cfg(target_os = "linux")]
mod cutfs;

/// The seeds a run with no range takes: few, because the test lives in the gate.
const DEFAULT_SEEDS: u64 = 4;

/// The seeds of each of the gate's ranges under a switch, from which a
/// range is held to having reached what it is a test of: a failing seed run
/// again alone is held to its own checks.
const GATE_SEEDS: usize = 24;

/// What a switch takes.
enum Takes {
    /// `1`, or `0` or nothing for off.
    Flag,
    Number,
    /// Numbers up to this one, a comma between two, one at least.
    Numbers(u64),
    Word(&'static [&'static str]),
    /// A key in hex, the empty one included.
    Hex,
}

/// Every switch of this file.
const SWITCHES: &[(&str, Takes)] = &[
    ("ZFUZZ_AUTOCACHE", Takes::Flag),
    ("ZFUZZ_CACHE", Takes::Word(&["1", "all", "off"])),
    ("ZFUZZ_CENSUS", Takes::Flag),
    ("ZFUZZ_CIPHER", Takes::Flag),
    ("ZFUZZ_CIPHERCACHE", Takes::Number),
    ("ZFUZZ_CONVERT", Takes::Flag),
    ("ZFUZZ_FORMSOFF", Takes::Flag),
    ("ZFUZZ_FROM", Takes::Number),
    ("ZFUZZ_HEADSFLIP", Takes::Flag),
    ("ZFUZZ_HISTORY", Takes::Hex),
    ("ZFUZZ_KEEPONE", Takes::Flag),
    ("ZFUZZ_KEYCHECK", Takes::Flag),
    ("ZFUZZ_MERGEPAR", Takes::Number),
    ("ZFUZZ_NOBURST", Takes::Flag),
    ("ZFUZZ_NOPUT", Takes::Flag),
    ("ZFUZZ_ONEFILE", Takes::Flag),
    ("ZFUZZ_OPS", Takes::Number),
    ("ZFUZZ_OPTVARY", Takes::Flag),
    ("ZFUZZ_PIN_CFG", Takes::Number),
    ("ZFUZZ_POWER", Takes::Word(&["0", "1"])),
    ("ZFUZZ_ROLLBACK", Takes::Flag),
    ("ZFUZZ_SCANEVERY", Takes::Flag),
    ("ZFUZZ_SEEDS", Takes::Numbers(u64::MAX)),
    ("ZFUZZ_SETTLEBUILDS", Takes::Flag),
    ("ZFUZZ_SETTLELATE", Takes::Flag),
    ("ZFUZZ_SHAPES", Takes::Numbers(KEY_SHAPES as u64 - 1)),
    ("ZFUZZ_SHARE", Takes::Word(&["1", "all"])),
    ("ZFUZZ_SPARSE", Takes::Flag),
    ("ZFUZZ_STRIDE", Takes::Flag),
    ("ZFUZZ_SYNCVARY", Takes::Flag),
    ("ZFUZZ_TO", Takes::Number),
    ("ZFUZZ_TRACE", Takes::Flag),
    ("ZFUZZ_VERBOSE", Takes::Flag),
    ("ZFUZZ_ZPAGES", Takes::Flag),
];

/// The numbers of a list, or none where a part of it is not one.
fn numbers(v: &str) -> Option<Vec<u64>> {
    v.split(',').map(|x| x.trim().parse().ok()).collect()
}

/// Why a switch set so is refused: a range that ran without what it was
/// asked for would be green and say nothing.
fn refused(name: &str, v: &str) -> Option<String> {
    let Some((_, takes)) = SWITCHES.iter().find(|(n, _)| *n == name) else {
        return Some(format!("{name}: no switch of the fuzz"));
    };
    let (ok, want) = match takes {
        Takes::Flag => (matches!(v, "" | "0" | "1"), "1 or 0".into()),
        Takes::Number => (v.parse::<u64>().is_ok(), "a number".into()),
        Takes::Numbers(most) => (
            numbers(v).is_some_and(|l| l.iter().all(|n| n <= most)),
            format!("numbers up to {most}, a comma between two"),
        ),
        Takes::Word(of) => (of.contains(&v), of.join(" or ")),
        Takes::Hex => (unhex(v).is_some(), "a key in hex".into()),
    };
    (!ok).then(|| format!("{name}={v}: it takes {want}"))
}

/// A switch's value where it is set, one its row takes: every range asks
/// `known_switches` first.
fn switch(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn env_u64(name: &str) -> Option<u64> {
    switch(name).map(|v| v.parse().expect("a number"))
}

fn env_flag(name: &str) -> bool {
    switch(name).as_deref() == Some("1")
}

/// Refuses a range whose environment names a switch this file has not, or
/// gives one a value it does not take.
fn known_switches() {
    let why: Vec<String> = std::env::vars_os()
        .filter_map(|(n, v)| Some((n.into_string().ok()?, v)))
        .filter(|(n, _)| n.starts_with("ZFUZZ_"))
        .filter_map(|(n, v)| refused(&n, &v.to_string_lossy()))
        .collect();
    assert!(why.is_empty(), "{}", why.join("\n"));
}

#[test]
fn a_switch_takes_what_its_row_says_and_nothing_else() {
    let takes = [
        ("CIPHER", "1"),
        ("CIPHER", "0"),
        ("OPTVARY", ""),
        ("FROM", "7"),
        ("SEEDS", "3, 4"),
        ("SHAPES", "0,9"),
        ("CACHE", "off"),
        ("SHARE", "all"),
        ("POWER", "0"),
        ("HISTORY", ""),
        ("HISTORY", "00ff"),
    ];
    for (n, v) in takes {
        assert_eq!(refused(&format!("ZFUZZ_{n}"), v), None);
    }
    let not = [
        ("CIPHERS", "1"),
        ("CIPHER", "true"),
        ("OPTVARY", "2"),
        ("FROM", "x"),
        ("FROM", ""),
        ("SEEDS", "abc"),
        ("SEEDS", ""),
        ("SEEDS", "3,x"),
        ("SHAPES", "10"),
        ("CACHE", "al"),
        ("SHARE", "al"),
        ("POWER", "off"),
        ("HISTORY", "0g"),
    ];
    for (n, v) in not {
        let why = refused(&format!("ZFUZZ_{n}"), v).unwrap_or_else(|| panic!("{n}={v} is taken"));
        assert!(why.contains(n), "{why}");
    }
}

/// A row nobody reads would be a switch taken and not followed, and a read
/// past `switch` one no row holds.
#[test]
fn every_switch_is_read_and_read_through_its_row() {
    let text = include_str!("fuzz.rs");
    for (n, takes) in SWITCHES {
        let by = |f: &str| text.contains(&format!("{f}(\"{n}\")"));
        let read = match takes {
            Takes::Flag => by("env_flag"),
            Takes::Number => by("env_u64"),
            _ => by("switch") && !by("env_flag") && !by("env_u64"),
        };
        assert!(read, "{n} is not read as its row has it");
    }
    assert_eq!(text.matches(concat!("env::", "var(\"")).count(), 0);
}

/// A generator of a seed's own is made from the seed and a number no other
/// is made from: two of one number draw the same, and some pairs of what
/// the two choose never come up.
#[test]
fn no_two_of_a_seeds_generators_are_one() {
    let text = include_str!("fuzz.rs");
    let mut of: Vec<&str> = text
        .split(" ^ 0x")
        .skip(1)
        .filter_map(|t| t.split([')', ',', ';']).next())
        .filter(|t| t.contains('_'))
        .collect();
    let all = of.len();
    assert!(all >= 12, "premise: the generators' numbers: {of:?}");
    of.sort_unstable();
    of.dedup();
    assert_eq!(of.len(), all, "a number twice, of {of:?}");
}

/// The ranges themselves refuse, each as a run of its own.
#[test]
fn a_range_with_a_switch_it_does_not_take_is_red() {
    for range in ["fuzz_range", "concurrent_range", "early_range"] {
        for (n, v, why) in [
            ("ZFUZZ_CIPHERS", "1", "no switch of the fuzz"),
            ("ZFUZZ_CACHE", "al", "it takes 1 or all or off"),
            ("ZFUZZ_TO", "0", "no seed"),
        ] {
            let mut run = std::process::Command::new(std::env::current_exe().unwrap());
            for (set, _) in SWITCHES {
                run.env_remove(set);
            }
            let out = run.args([range, "--exact"]).env(n, v).output().unwrap();
            let said = [out.stdout, out.stderr].concat();
            let said = String::from_utf8_lossy(&said);
            assert!(!out.status.success(), "{range} with {n}={v} is green");
            assert!(said.contains(why), "{range}, {n}={v}: {said}");
        }
    }
}

/// Whether the `z` store is kept in one file (`ZFUZZ_ONEFILE`).
fn one_file_on() -> bool {
    env_flag("ZFUZZ_ONEFILE")
}

/// Whether the `z` store checks its key sections as they are read
/// (`ZFUZZ_KEYCHECK`, `KeyCheck::AtFirstRead`), where `r` checks them at
/// its open.
fn keycheck_on() -> bool {
    env_flag("ZFUZZ_KEYCHECK")
}

/// `ZFUZZ_SHARE`: 0 unset, 1 where the seed's own draws hold its log with
/// no frames, 2 with every seed made to.
fn share_mode() -> u8 {
    match switch("ZFUZZ_SHARE").as_deref() {
        Some("1") => 1,
        Some("all") => 2,
        _ => 0,
    }
}

/// Whether the seed writes through handles: the knob, and a configuration
/// in which the stores share their live table on demand
/// (`Options::shares`).
fn shares(c: &Cfg) -> bool {
    (share_mode() > 0 || c.in_place) && matches!(c.sync, SyncPolicy::Explicit) && !c.held_frames
}

fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_flag("ZFUZZ_TRACE"))
}

macro_rules! trace {
    ($($arg:tt)*) => {
        if trace_on() {
            eprintln!($($arg)*);
        }
    };
}

thread_local! {
    /// The next key `drop_batch` makes a run of ordered ingest of.
    static RUN_KEY: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The step a seed has reached. The checks that fail and the calls that
    /// return an error are far from the loop that knows it, and the failure
    /// line names it.
    static STEP: std::cell::Cell<i64> = const { std::cell::Cell::new(-1) };
    /// Whether this thread's seeds keep `z` under a cipher: the test that
    /// runs the range so sets it, and `ZFUZZ_CIPHER` sets it for every
    /// test. A thread's and not the process's, since the tests of a binary
    /// run beside each other.
    static CIPHER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The cache a store under a cipher is given, in bytes, for the test
    /// that runs the range under one too small for its stores.
    static CIPHER_CACHE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Whether the `z` store has the compact form forced on, for the test
    /// that runs the range so; `ZFUZZ_ZPAGES` sets it for every test.
    static ZPAGES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn zpages_forced() -> bool {
    ZPAGES.get() || env_flag("ZFUZZ_ZPAGES")
}

fn under_cipher() -> bool {
    CIPHER.get() || env_flag("ZFUZZ_CIPHER")
}

type Model = BTreeMap<Vec<u8>, Vec<Vec<u8>>>;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for _ in 0..8 {
            r.next();
        }
        r
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, pct: usize) -> bool {
        self.below(100) < pct
    }
}

fn show(k: &[u8]) -> String {
    k.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("")
}

#[derive(Clone, Debug)]
struct Cfg {
    seal_bytes: usize,
    partition_bytes: Option<usize>,
    l0_trigger: usize,
    inline_bytes: Option<usize>,
    cache: bool,
    upkeep: Upkeep,
    bg: bool,
    sync: SyncPolicy,
    ops: usize,
    keys: usize,
    big: bool,
    compact: bool,
    promote: bool,
    /// The record coding with its tails stored raw
    /// (`Options::zpages_raw_tails`, off); on in some seeds under
    /// `ZFUZZ_OPTVARY`.
    raw_tails: bool,
    /// A point read's first touch of a group decoded in part with the
    /// memo's admission at the second (`Options::zpages_point_part`), and
    /// the table of where the keys read through the memo lie
    /// (`Options::zpages_point_keys`): each off in a quarter of the seeds
    /// under `ZFUZZ_OPTVARY`, so the shape before is read against the model
    /// too. Drawn from a generator of their own, seeded from the seed's
    /// and leaving it where it stood, so that no seed's other draws moved
    /// when these were added.
    point_part: bool,
    point_keys: bool,
    /// The block path's cursor steps the fence to the next entry
    /// (`Options::zpages_cursor_steps`) and a sparse stride walk steps its
    /// key by the field (`Options::zpages_stride_step_direct`): each on in
    /// half the seeds under `ZFUZZ_OPTVARY`, the side generator's next two
    /// draws, and off otherwise, as the engine has them.
    cursor_steps: bool,
    stride_direct: bool,
    /// A bounds walk places a block boundary by its head
    /// (`Options::bounds_by_heads`) and a landing leaves its pieces' bounds
    /// where no table stands to read them (`Options::land_bounds_read`):
    /// each off in half the seeds under `ZFUZZ_OPTVARY`, the side
    /// generator's next two draws, and on otherwise, as the engine has
    /// them.
    bounds_heads: bool,
    land_bounds: bool,
    /// A third merge in flight while the writer's commits see no read
    /// (`Options::merge_parallel_quiet` at three): off in half the seeds
    /// under `ZFUZZ_OPTVARY`, the side generator's next draw, and on
    /// otherwise, as the engine has it.
    merge_quiet: bool,
    /// The log held in the process (`SyncPolicy::Explicit`, which `sync`
    /// then is) in a quarter of the seeds under `ZFUZZ_OPTVARY`, and in
    /// half of those to a cap of two kibibytes (`Options::wal_hold_bytes`),
    /// so that it spills between its seals: the side generator's next two
    /// draws. Such a seed's store is dropped at half its reopens and
    /// closed at the rest, so the open replays what the drop wrote over
    /// the gaps the dropped frames left.
    hold_small: bool,
    /// The held log with no frames (`Options::held_frames` off), in half
    /// the seeds that hold their log: the side generator's draw after the
    /// layered read's. Such a seed's store is closed at every reopen, since
    /// a drop keeps nothing a drain has not covered.
    held_frames: bool,
    /// The `z` store's puts overwrite a value of their length where it lies
    /// (`Options::put_in_place`): in a quarter of the seeds that hold their
    /// log, the side generator's draw after the memtable hash's; `r` appends
    /// every put over the same writes. Where the log builds frames, with the
    /// cache off and the upkeep inline on `z` alone, since the engine
    /// refuses the overwrite beside them, and a handle claimed on `z` only
    /// where nothing is staged, as the store asks (`claim`), after which
    /// `z` appends beside it. Where it builds none the puts of `z` go to a
    /// shared table, and the seed is one that shares (`shares`).
    /// Such a seed makes a fifth of its writes puts of eight-byte values,
    /// out of the appends' share.
    in_place: bool,
    /// A run of ordered ingest begun in a file made ahead of it
    /// (`Options::run_spare`): off in a quarter of the seeds under
    /// `ZFUZZ_OPTVARY`, the side generator's draw after the overwrite's,
    /// and on otherwise, as the engine has it, so a run that makes its own
    /// file is held to the model beside one that finds it made.
    run_spare: bool,
    /// A copy's prefetch by the span its walk reads
    /// (`Options::copy_prefetch_span`): on in a quarter of the seeds under
    /// `ZFUZZ_OPTVARY`, the side generator's draw after those, and off
    /// otherwise, as the engine has it.
    copy_span: bool,
    /// A copy's claim to its entries' ranks carried across a merge that
    /// kept its partition's keys (`Options::identity_by_keys`): off in a
    /// quarter of the seeds under `ZFUZZ_OPTVARY`, the side generator's
    /// draw after the span's, and on otherwise, as the engine has it, so a
    /// claim by the partition's keys is held to the model beside a claim
    /// by its file.
    identity_keys: bool,
    /// A copy of fixed-size records held as one stream
    /// (`Options::copy_packed`): on in half the seeds under
    /// `ZFUZZ_OPTVARY`, the side generator's draw after the claim's, and
    /// on otherwise, as the engine has it. The stride steer's keys and
    /// values are of one length each for most of a seed's writes, so
    /// `ZFUZZ_STRIDE` with the cache on is where the copies pack, and its
    /// deletes, runs and odd widths are what unpack them.
    copy_packed: bool,
    /// A held log's bursts filed by their commits
    /// (`Options::held_bursts_lend` off): in a quarter of the seeds under
    /// `ZFUZZ_OPTVARY`, the side generator's next draw.
    held_files: bool,
    /// A held log's run writing each commit to its file as it returns
    /// (`Options::held_runs_whole` off): in a quarter of the seeds under
    /// `ZFUZZ_OPTVARY`, from a generator of its own.
    held_run_out: bool,
    /// A settle's conversion that leaves the fill no walk
    /// (`Options::settle_convert_fills` off): in a quarter of the seeds
    /// under `ZFUZZ_OPTVARY`, the side generator's draw after those.
    settle_quiet: bool,
    /// Whether a flush partitions what it sealed
    /// (`Options::partition_on_flush`), off in a quarter of the seeds under
    /// `ZFUZZ_OPTVARY`: a flush that does not partition leaves a merge in
    /// flight to land and owes it what it would schedule (`drains_owed`).
    flush_partitions: bool,
    /// A merge's cut ahead of a key short of the key section's limit
    /// (`Db::set_merge_cut_bytes`): in half the seeds under
    /// `ZFUZZ_OPTVARY`, at a few hundred bytes to tens of kibibytes, the
    /// side generator's last two draws.
    merge_cut: Option<usize>,
    /// Under `ZFUZZ_STRIDE`, the stride form's steer; `None` without it.
    stride: Option<StrideSteer>,
    /// The options no other knob varies.
    more: More,
}

/// Options drawn under `ZFUZZ_OPTVARY` by a generator of their own, each at
/// the engine's default in most seeds and in every seed without the knob.
/// The ones a knob of its own sets for every seed (`ZFUZZ_KEEPONE`,
/// `ZFUZZ_AUTOCACHE`, `ZFUZZ_MERGEPAR`, `ZFUZZ_FORMSOFF`,
/// `ZFUZZ_SETTLEBUILDS`, `ZFUZZ_SETTLELATE`) are as the knob says there.
#[derive(Clone, Debug, Default)]
struct More {
    keep_one: bool,
    auto_cache: bool,
    merge_par: Option<usize>,
    /// The log's retired files removed, where the engine writes them again
    /// (`Options::recycle_wal`).
    no_recycle: bool,
    forms_off: bool,
    /// The commits' forms under a small cache, or left to the scans.
    settle_builds: bool,
    settle_late: bool,
    /// `Options::memory_budget`.
    budget: Option<u64>,
    /// `Options::background_io` at `Low`.
    low_io: bool,
    /// `Options::seal_sync_every`.
    sync_every: usize,
    /// `Options::read_advice` other than the adaptive one.
    advice: Option<supdb::ReadAdvice>,
    /// `Options::scan_readahead_bytes`.
    readahead: Option<usize>,
    /// `SegmentOptions::parallel_index` off, `compact_records` off, and
    /// the block's target size.
    serial_index: bool,
    full_records: bool,
    block: Option<usize>,
    /// Runs past this many bytes in blocks, of 128 bytes where `block`
    /// draws none: segments whose blocks outweigh their records, whose
    /// writers hold the records (`Db::writer_turns`).
    out_of_line: Option<usize>,
    /// `KeyCheck::Never`, on both stores.
    unchecked: bool,
}

impl More {
    fn pick(r: &mut Rng) -> More {
        More {
            keep_one: r.chance(15),
            auto_cache: r.chance(15),
            merge_par: r.chance(25).then(|| 1 + r.below(4)),
            no_recycle: r.chance(25),
            forms_off: r.chance(15),
            settle_builds: r.chance(15),
            settle_late: r.chance(15),
            // From the least a store takes up (`Options::memory_budget`).
            budget: r
                .chance(25)
                .then(|| [16 << 20, 64 << 20, 1 << 30][r.below(3)]),
            low_io: r.chance(15),
            sync_every: if r.chance(15) { 4 << 10 } else { 0 },
            advice: r
                .chance(25)
                .then(|| [supdb::ReadAdvice::Normal, supdb::ReadAdvice::Random][r.below(2)]),
            readahead: r.chance(15).then(|| [0, 4 << 10][r.below(2)]),
            serial_index: r.chance(25),
            full_records: r.chance(15),
            block: r.chance(25).then(|| [512, 4 << 10][r.below(2)]),
            unchecked: r.chance(15),
            // The last draw, so that every other is what it was.
            out_of_line: r.chance(25).then(|| [1, 16, 48][r.below(3)]),
        }
    }
}

/// Whether the stride form is forced on the `z` store and the seed steered
/// toward it (`ZFUZZ_STRIDE`, with the form forced).
fn stride_on() -> bool {
    env_flag("ZFUZZ_STRIDE") && env_flag("ZFUZZ_ZPAGES")
}

/// Whether the `z` store's stride form takes keys with gaps between their
/// numbers, in the sparse form (`ZFUZZ_SPARSE`, with the stride form
/// forced).
fn sparse_on() -> bool {
    stride_on() && env_flag("ZFUZZ_SPARSE")
}

/// Where a stride seed's run of numbers starts: at zero, at the field's top
/// less the run, which a key past the run's last would overflow, or
/// anywhere in the field.
#[derive(Clone, Copy, Debug)]
enum RunBase {
    Zero,
    Top,
    Any,
}

/// A seed's steer toward the stride form (`ZFUZZ_STRIDE`). A partition
/// qualifies where its keys are one length, a prefix and then a number of
/// one width, every number between its first and last present, and every
/// record one inline value of one width with no flag; so the pool is a run
/// of numbers at one width under one prefix -- zero-padded decimal, or
/// big-endian in a quarter of the seeds -- most values take one width, and
/// every key is written once before the steps in most seeds, in key order
/// (a direct run) or shuffled. What makes a partition decline comes at
/// rates the seed draws: deletes (holes, and a promoted piece's tombstone
/// flags), runs of values and appends to a key that has one (a record of
/// more than one value), values of another width, numbers taken out of the
/// pool and keys of another shape put into it -- none of them in some
/// seeds, a few in most, and in some enough that most partitions decline,
/// so that the seals and merges rewrite partitions from one form into the
/// other both ways. A partition's puts reach a piece as a tombstone and a
/// value, which a merge folds into one value and a promotion keeps; both
/// are read against the model through the stride files and the raw twin.
/// Drawn from a generator of its own (`pick_cfg`), so that with the switch
/// off no draw of any seed moves.
#[derive(Clone, Debug)]
struct StrideSteer {
    /// `Options::zpages_stride_trust_built`, both ways across seeds.
    trust: bool,
    /// The keys: `prefix`, then the number in `d` bytes, big-endian where
    /// `be`, zero-padded decimal otherwise, from `base`.
    be: bool,
    prefix: Vec<u8>,
    d: usize,
    base: RunBase,
    /// The width most values take: one byte to a page, the inline limit's
    /// either side among them, so that a value past it, not inline, makes
    /// its partition decline in the seeds that keep the default limit.
    w: usize,
    /// Chances in a thousand that a write deletes, appends a run of
    /// values, appends one value rather than putting it, or that a value
    /// takes another width.
    delete: usize,
    multi: usize,
    append: usize,
    odd: usize,
    /// Numbers taken out of the run, and keys of another shape put into
    /// the pool among the run's.
    gaps: usize,
    foreign: usize,
    /// Every key of the pool written once before the steps, and whether in
    /// key order.
    preload: bool,
    ordered: bool,
    /// The ordered bursts' keys put rather than appended.
    burst_puts: bool,
}

impl StrideSteer {
    fn pick(r: &mut Rng) -> StrideSteer {
        let be = r.chance(25);
        let d = if be {
            [1, 2, 3, 4, 6, 8][r.below(6)]
        } else {
            [3, 4, 5, 6, 8, 12, 16, 19][r.below(8)]
        };
        let prefix: &[u8] = if be {
            [&b""[..], b"\x01", b"b/", b"\x00\x00"][r.below(4)]
        } else {
            [&b""[..], b"k", b"user", b"a/long/common/prefix/", b"\x01"][r.below(5)]
        };
        let base = match r.below(5) {
            0 | 1 => RunBase::Zero,
            2 => RunBase::Top,
            _ => RunBase::Any,
        };
        let w = [1, 3, 4, 8, 8, 8, 13, 16, 16, 24, 100, 256, 257, 1000, 4096][r.below(15)];
        let (delete, multi, append, odd) = match r.below(20) {
            0..=6 => (0, 0, 0, 0),
            7..=14 => (8, 4, 15, 4),
            _ => (40, 25, 80, 30),
        };
        let gaps = if r.chance(15) { 1 + r.below(3) } else { 0 };
        let foreign = if r.chance(15) { 1 + r.below(3) } else { 0 };
        let preload = r.chance(85);
        let ordered = r.chance(60);
        let burst_puts = r.chance(30);
        StrideSteer {
            trust: r.chance(50),
            be,
            prefix: prefix.to_vec(),
            d,
            base,
            w,
            delete,
            multi,
            append,
            odd,
            gaps,
            foreign,
            preload,
            ordered,
            burst_puts,
        }
    }

    /// Under `ZFUZZ_SPARSE`, whether the seed's keys are hex digits and
    /// not decimal ones, and of which case: from what the seed drew
    /// already, so that the switch adds no draw -- a decimal field a u64 of
    /// hex digits fits, an odd value width, and the case the trust says.
    fn hex(&self) -> Option<bool> {
        (sparse_on() && !self.be && self.d <= 16 && self.w % 2 == 1).then_some(self.trust)
    }

    /// The largest number the field holds.
    fn top(&self) -> u64 {
        if self.be {
            u64::MAX >> (8 * (8 - self.d))
        } else if self.hex().is_some() {
            u64::MAX >> (4 * (16 - self.d))
        } else {
            10u64.pow(self.d as u32) - 1
        }
    }

    fn key(&self, x: u64) -> Vec<u8> {
        let mut k = self.prefix.clone();
        if self.be {
            k.extend_from_slice(&x.to_be_bytes()[8 - self.d..]);
        } else {
            match self.hex() {
                Some(true) => k.extend(format!("{x:0w$X}", w = self.d).bytes()),
                Some(false) => k.extend(format!("{x:0w$x}", w = self.d).bytes()),
                None => k.extend(format!("{x:0w$}", w = self.d).bytes()),
            }
        }
        k
    }

    /// The seed's pool: `n` numbers from the run's base, as many as the
    /// field holds, less the gaps -- never the run's ends, so that the gap
    /// is a hole and not a shorter run -- and with the foreign keys among
    /// them: a run key with a byte more, a byte short, or its last byte
    /// changed -- past a digit's in decimal, to the byte's top in
    /// big-endian, another number there and maybe one past the run -- each
    /// sorting among the run's keys or beside them.
    fn pool(&self, rng: &mut Rng, n: usize) -> Vec<Vec<u8>> {
        let top = self.top();
        let n = (n as u64).min(top.saturating_add(1)).max(1);
        let last_base = top - (n - 1);
        let base = match self.base {
            RunBase::Zero => 0,
            RunBase::Top => last_base,
            RunBase::Any => rng.next() % last_base.saturating_add(1),
        };
        let mut nums: Vec<u64> = (0..n).map(|i| base + i).collect();
        // Under `ZFUZZ_SPARSE`, where the seed takes no number out of a run
        // and the field has room, no run at all: numbers scattered over the
        // field, as random ids are over theirs.
        if sparse_on() && self.gaps == 0 && top / 8 > n {
            let mut scattered: BTreeSet<u64> = BTreeSet::new();
            while (scattered.len() as u64) < n {
                scattered.insert(rng.next() % top.saturating_add(1).max(1));
            }
            nums = scattered.into_iter().collect();
        }
        for _ in 0..self.gaps {
            if nums.len() > 2 {
                nums.remove(1 + rng.below(nums.len() - 2));
            }
        }
        let mut set: BTreeSet<Vec<u8>> = nums.iter().map(|&x| self.key(x)).collect();
        for _ in 0..self.foreign {
            let mut k = self.key(nums[rng.below(nums.len())]);
            match rng.below(3) {
                0 => k.push(if self.be { 0 } else { b'x' }),
                1 => *k.last_mut().unwrap() = if self.be { 0xff } else { b':' },
                _ => {
                    k.pop();
                }
            }
            set.insert(k);
        }
        set.into_iter().collect()
    }

    /// A value of the seed's width, or of another at the seed's rate: one
    /// byte either side of it, none, or past twice it. Random bytes, so
    /// that a value read from the wrong slot is not the one asked for.
    fn value(&self, rng: &mut Rng) -> Vec<u8> {
        let w = if rng.below(1000) < self.odd {
            match rng.below(4) {
                0 => self.w + 1,
                1 => self.w - 1,
                2 => 0,
                _ => 2 * self.w + 3,
            }
        } else {
            self.w
        };
        let mut v = Vec::with_capacity(w + 8);
        while v.len() < w {
            v.extend_from_slice(&rng.next().to_le_bytes());
        }
        v.truncate(w);
        v
    }

    /// A step's writes to `k`: a put of one value, or at the seed's rates a
    /// delete, a run of values, or one value appended.
    fn ops(&self, rng: &mut Rng, k: &[u8]) -> Vec<Op> {
        let r = rng.below(1000);
        let k = k.to_vec();
        if r < self.delete {
            vec![Op::Delete(k)]
        } else if r < self.delete + self.multi {
            (0..2 + rng.below(3))
                .map(|_| Op::Append(k.clone(), self.value(rng)))
                .collect()
        } else if r < self.delete + self.multi + self.append || env_flag("ZFUZZ_NOPUT") {
            vec![Op::Append(k, self.value(rng))]
        } else {
            vec![Op::Put(k, self.value(rng))]
        }
    }
}

/// One write, made to a store.
fn make(op: &Op, d: &mut Db) {
    match op {
        Op::Append(k, v) => d.append(k, v),
        Op::Delete(k) => d.delete(k),
        Op::Put(k, v) => d.put(k, v),
    }
}

/// One write, staged for the model, made to both stores and noted in the
/// seed's record.
fn write(op: Op, staged: &mut Vec<Op>, z: &mut Db, r: &mut Db) {
    power_beside_shared(z, r);
    make(&op, z);
    make(&op, r);
    note(Rec::Write {
        step: STEP.get(),
        op: op.clone(),
    });
    staged.push(op);
}

/// A run of appends, or of puts, written to both stores in one call
/// (`Db::append_batch`, `Db::put_batch`), and staged and noted as `write`
/// does each.
fn write_batch(ops: Vec<Op>, staged: &mut Vec<Op>, z: &mut Db, r: &mut Db) {
    power_beside_shared(z, r);
    let mut puts = 0;
    let items: Vec<(&[u8], &[u8])> = ops
        .iter()
        .map(|op| match op {
            Op::Append(k, v) => (&k[..], &v[..]),
            Op::Put(k, v) => {
                puts += 1;
                (&k[..], &v[..])
            }
            Op::Delete(_) => unreachable!("a batch appends or puts"),
        })
        .collect();
    assert!(puts == 0 || puts == items.len(), "a batch of one kind");
    for d in [z, r] {
        match puts {
            0 => d.append_batch(&items),
            _ => d.put_batch(&items),
        }
    }
    drop(items);
    for op in ops {
        note(Rec::Write {
            step: STEP.get(),
            op: op.clone(),
        });
        staged.push(op);
    }
}

/// Whether a seed runs with the block cache on. The chance is drawn whenever
/// the cache is wanted, so `all` and `off` leave the rest of a seed's stream
/// as `1` has it.
fn cache_asked(rng: &mut Rng, want_cache: bool) -> bool {
    if !want_cache {
        return false;
    }
    let drawn = rng.chance(20);
    match switch("ZFUZZ_CACHE").as_deref() {
        Some("all") => true,
        Some("off") => false,
        _ => drawn,
    }
}

fn pick_cfg(rng: &mut Rng, want_cache: bool) -> Cfg {
    let vary = env_flag("ZFUZZ_OPTVARY");
    let mut side = Rng::new(rng.0 ^ 0x9017_7A27_0000_0001);
    // The third is the draw `zpages_scan_admit` took, kept so that the
    // draws after it stand.
    let (part_off, keys_off, _) = (side.chance(25), side.chance(25), side.chance(25));
    // The draw `zpages_walk_part` took, kept so that the draws after it
    // stand.
    let _ = side.chance(25);
    // The draw `promote_starts` took, kept so that the draws after it
    // stand.
    let _ = side.chance(25);
    let (steps_on, direct_on) = (side.chance(50), side.chance(50));
    let (heads_on, land_on) = (side.chance(50), side.chance(50));
    let quiet_on = side.chance(50);
    // The draw `merge_quiet_any_gate` took, kept so that the draws after
    // it stand.
    let _ = side.chance(50);
    // The draws `point_fixed` and `point_lone` took, kept so that the
    // draws after them stand.
    let _ = side.chance(25);
    let _ = side.chance(25);
    let (explicit_on, hold_small) = (side.chance(25), side.chance(50));
    // The draw `point_layers_lean` took, kept so that the draws after it
    // stand.
    let _ = side.chance(25);
    let no_frames = side.chance(50);
    // The draws `point_record_ahead` and `point_live_first` took, kept so
    // that the draws after them stand.
    let _ = side.chance(25);
    let _ = side.chance(25);
    // The draw `mem_hash_fold` took, kept so that the draws after it stand.
    let _ = side.chance(25);
    let in_place = side.chance(25);
    let spare_off = side.chance(25);
    let _ = side.chance(25);
    let _ = side.chance(25);
    let copy_span = side.chance(25);
    let identity_blob = side.chance(25);
    let copy_packed = side.chance(50);
    // The draw `upkeep_inline_min` took, kept so that the draws after it
    // stand.
    let (_, held_files) = (side.chance(25), side.chance(25));
    let _ = side.chance(25);
    let _ = side.chance(25);
    let _ = side.chance(25);
    let _ = side.chance(25);
    let settle_quiet = side.chance(25);
    let (cut_low, cut_pick) = (side.chance(50), side.below(4));
    // Generators of their own, as `side` is, so that neither switch moves
    // any of the draws below.
    let more = if vary {
        More::pick(&mut Rng::new(rng.0 ^ 0x5791_DE57_0000_0004))
    } else {
        More::default()
    };
    let stride =
        stride_on().then(|| StrideSteer::pick(&mut Rng::new(rng.0 ^ 0x5791_DE57_0000_0002)));
    Cfg {
        seal_bytes: [2 << 10, 4 << 10, 8 << 10, 16 << 10, 32 << 10][rng.below(5)],
        partition_bytes: match rng.below(4) {
            0 => None,
            1 => Some(1 << 10),
            2 => Some(4 << 10),
            _ => Some(16 << 10),
        },
        l0_trigger: 2 + rng.below(3),
        inline_bytes: if rng.chance(30) { Some(1 << 16) } else { None },
        cache: cache_asked(rng, want_cache),
        upkeep: match rng.below(5) {
            0 => Upkeep::Inline,
            1 => Upkeep::Background(2),
            2 => Upkeep::Background(3),
            _ => Upkeep::Background(1),
        },
        bg: rng.chance(75),
        sync: {
            // Drawn as it always was, so that the draws after it stand,
            // and replaced where the seed holds its log.
            let drawn = match (rng.chance(50), env_flag("ZFUZZ_SYNCVARY")) {
                (_, true) => [
                    SyncPolicy::Always,
                    SyncPolicy::EveryN(1),
                    SyncPolicy::EveryN(8),
                    SyncPolicy::EveryN(u32::MAX),
                ][rng.below(4)],
                (true, false) => SyncPolicy::Always,
                (false, false) => SyncPolicy::EveryN(8),
            };
            if vary && explicit_on {
                SyncPolicy::Explicit
            } else {
                drawn
            }
        },
        ops: 600 + rng.below(1800),
        keys: 40 + rng.below(500),
        big: rng.chance(25),
        compact: !(env_flag("ZFUZZ_OPTVARY") && rng.chance(15)),
        promote: !(env_flag("ZFUZZ_OPTVARY") && rng.chance(15)),
        raw_tails: {
            // The draws the checked views, the memo asked first and the
            // block's one cursor took (`Options::zpages_trusted_views`,
            // `Options::zpages_memo_first`, `Options::zpages_block_cursor`,
            // gone), kept so that no seed's draws after them move.
            let _ = !(env_flag("ZFUZZ_OPTVARY") && rng.chance(15));
            let _ = env_flag("ZFUZZ_OPTVARY") && rng.chance(15);
            let _ = !(env_flag("ZFUZZ_OPTVARY") && rng.chance(15));
            // The draws the compressed record coding, the fence's tree and
            // the memo's victim hint took (`Options::zpages_record_coding`,
            // `Options::zpages_fence_tree`, `Options::zpages_memo_ahead`,
            // gone), kept so that no seed's draws after them move.
            let _ = env_flag("ZFUZZ_OPTVARY") && rng.chance(25);
            let _ = env_flag("ZFUZZ_OPTVARY") && rng.chance(25);
            let _ = !(env_flag("ZFUZZ_OPTVARY") && rng.chance(15));
            // The draws the start cache and the stored-whole form took
            // (`Options::scan_start_cache`, `Options::zpages_store_all`,
            // gone), kept so that no seed's draws after them move.
            let _ = env_flag("ZFUZZ_OPTVARY") && rng.chance(25);
            let _ = env_flag("ZFUZZ_OPTVARY") && rng.chance(25);
            env_flag("ZFUZZ_OPTVARY") && rng.chance(25)
        },
        point_part: !(vary && part_off),
        point_keys: !(vary && keys_off),
        cursor_steps: vary && steps_on,
        stride_direct: vary && direct_on,
        bounds_heads: !(vary && heads_on),
        land_bounds: !(vary && land_on),
        merge_quiet: !(vary && quiet_on),
        hold_small: vary && explicit_on && hold_small,
        held_frames: !(vary && explicit_on && no_frames),
        in_place: vary && explicit_on && in_place,
        run_spare: !(vary && spare_off),
        copy_span: vary && copy_span,
        identity_keys: !(vary && identity_blob),
        copy_packed: !vary || copy_packed,
        held_files: vary && held_files,
        held_run_out: vary && Rng::new(rng.0 ^ 0x5791_DE57_0000_0005).chance(25),
        settle_quiet: vary && settle_quiet,
        // A generator of its own, as `stride`'s, so that no draw moves.
        flush_partitions: !(vary && Rng::new(rng.0 ^ 0x5791_DE57_0000_0003).chance(25)),
        merge_cut: (vary && cut_low).then(|| [300, 2 << 10, 16 << 10, 40 << 10][cut_pick]),
        stride,
        more,
    }
}

fn opts(c: &Cfg) -> Options {
    let mut o = Options {
        scan_block_cache: c.cache,
        seal_bytes: c.seal_bytes,
        partition_bytes: c.partition_bytes,
        l0_trigger: c.l0_trigger,
        upkeep: c.upkeep,
        publish_in_background: c.bg,
        sync: c.sync,
        compact: c.compact,
        promote: c.promote,
        partition_on_flush: c.flush_partitions,
        zpages_raw_tails: c.raw_tails,
        zpages_point_part: c.point_part,
        zpages_point_keys: c.point_keys,
        run_spare: c.run_spare,
        copy_prefetch_span: c.copy_span,
        identity_by_keys: c.identity_keys,
        copy_packed: c.copy_packed,
        zpages_cursor_steps: c.cursor_steps,
        zpages_stride_step_direct: c.stride_direct,
        bounds_by_heads: c.bounds_heads,
        land_bounds_read: c.land_bounds,
        merge_parallel_quiet: if c.merge_quiet { 3 } else { 0 },
        held_frames: c.held_frames,
        wal_hold_bytes: if c.hold_small {
            2 << 10
        } else {
            Options::default().wal_hold_bytes
        },
        // The block form unless the seed draws the other (`opts_z`,
        // `ZFUZZ_STRIDE`), whichever the engine ships: the pair is read
        // through both by the two draws, and a re-code policy, which the
        // engine refuses beside the stride form, is drawn only without it.
        zpages_stride: supdb::ZStride::Off,
        ..Options::default()
    };
    if let Some(i) = c.inline_bytes {
        o.inline_bytes = i;
    }
    if env_flag("ZFUZZ_CENSUS") {
        o.zpages = supdb::ZPages::Off;
    }
    let m = &c.more;
    if env_flag("ZFUZZ_KEEPONE") || m.keep_one {
        o.upkeep_keep_bytes = 1;
    }
    if env_flag("ZFUZZ_AUTOCACHE") || m.auto_cache {
        o.scan_cache_auto_bytes = 64 << 10;
    }
    if let Some(n) = env_u64("ZFUZZ_MERGEPAR")
        .map(|n| n as usize)
        .or(m.merge_par)
    {
        o.merge_parallel = n;
    }
    o.recycle_wal = !m.no_recycle;
    o.memory_budget = m.budget;
    if m.low_io {
        o.background_io = supdb::BackgroundIo::Low;
    }
    o.seal_sync_every = m.sync_every;
    if let Some(a) = m.advice {
        o.read_advice = a;
    }
    if let Some(n) = m.readahead {
        o.scan_readahead_bytes = n;
    }
    o.segment.parallel_index = !m.serial_index;
    o.segment.compact_records = !m.full_records;
    if let Some(n) = m.block {
        o.segment.block_size = n;
    }
    if let Some(n) = m.out_of_line {
        o.inline_bytes = n;
        o.segment.block_size = m.block.unwrap_or(128);
    }
    if m.unchecked {
        o.key_check = supdb::KeyCheck::Never;
    }
    o
}

/// The `z` store's options: the pair's, and under `ZFUZZ_ZPAGES` the
/// compact form forced on with no size floor, so that every partition of
/// `z` is read and scanned through a form file while `r` reads the raw form
/// over the same writes -- the strongest check a second read path has.
fn opts_z(c: &Cfg) -> Options {
    let mut o = opts(c);
    // Under `ZFUZZ_ONEFILE` the store is kept in one file.
    o.one_file = one_file_on();
    // Under `ZFUZZ_KEYCHECK` its key sections are checked as they are read.
    if keycheck_on() {
        o.key_check = supdb::KeyCheck::AtFirstRead;
    }
    if zpages_forced() {
        o.zpages = supdb::ZPages::Always;
        o.zpages_min_bytes = 0;
    }
    // Under `ZFUZZ_STRIDE` every build of a form file asks for the stride
    // form and builds the block body where the partition declines it.
    if let Some(s) = &c.stride {
        o.zpages_stride = supdb::ZStride::Forced;
        o.zpages_stride_trust_built = s.trust;
        // And under `ZFUZZ_SPARSE` the form takes a run with gaps.
        o.zpages_stride_sparse = sparse_on();
    }
    // Under `ZFUZZ_SETTLELATE` the commits leave their batches to the
    // backlog bound and the scans, the shape before a commit near reads
    // filed its own and built the blocks it filed into
    // (`Options::forms_settle_every`, `forms_settle_builds`), so the arm
    // that keeps it is read against the raw store too.
    if env_flag("ZFUZZ_SETTLELATE") || c.more.settle_late {
        o.forms_settle_every = false;
        o.forms_settle_builds = false;
    }
    // Under `ZFUZZ_SETTLEBUILDS` every commit near reads files its batch
    // and builds the blocks it filed into that held no form
    // (`Options::forms_settle_every`, `forms_settle_builds`), under a
    // budget small enough to shed, so the forms the commits build, the
    // patches on them and the sheds are read against the raw store.
    if env_flag("ZFUZZ_SETTLEBUILDS") || c.more.settle_builds {
        o.forms_settle_every = true;
        o.forms_settle_builds = true;
        if c.cache {
            o.scan_cache_bytes = 64 << 10;
            o.forms_to_fit = true;
        }
    }
    // Under `ZFUZZ_FORMSOFF`, with the form forced so that the gate is the
    // compact form's, the `z` store's handles give their forms up for the
    // merge path and take them back every three scans whatever their
    // starts (`Options::scan_forms_off_unreused`, `scan_forms_off_flip`),
    // so every switch, with the writes, seals and landings between them,
    // is read against the raw store; and a writer whose forms are off
    // takes them back at the commit that makes three writes in a row with
    // no scan between (`Options::scan_forms_off_stale_writes`), the exit a
    // commit makes.
    if env_flag("ZFUZZ_FORMSOFF") || (c.more.forms_off && zpages_forced()) {
        o.scan_forms_off_unreused = true;
        o.scan_forms_off_window = 3;
        o.scan_forms_off_flip = true;
        o.scan_forms_off_stale_writes = 3;
    }
    // Under `ZFUZZ_CIPHER` the `z` store is kept under a cipher
    // (`Encryption::Cipher`) while `r` is in the clear over the same writes:
    // its files in memory, its directory sealed, its ordered bursts through
    // the log, and a crash there a store whose memory is gone, reopened
    // from what its directory holds.
    o = with_cipher(o);
    o.held_bursts_lend = !c.held_files;
    o.held_runs_whole = !c.held_run_out;
    o.settle_convert_fills = !c.settle_quiet;
    // Last, over whatever the flags set: the overwrite and what it needs, the
    // one writer's table read by no thread of the engine's where the log
    // builds frames, and a shared table where it builds none.
    if c.in_place {
        o.put_in_place = true;
        if c.held_frames {
            o.scan_block_cache = false;
            o.upkeep = Upkeep::Inline;
        }
    }
    o
}

/// `o` under a cipher where the thread's seeds run so (`under_cipher`), and
/// as it is otherwise.
fn with_cipher(o: Options) -> Options {
    if under_cipher() {
        // A run under the switch in a build without the cipher is refused,
        // never run in the clear under its name.
        #[cfg(not(feature = "cipher"))]
        panic!("ZFUZZ_CIPHER asks for a store under a cipher, and this build has none: --features cipher");
        #[cfg(feature = "cipher")]
        let mut o = o;
        #[cfg(feature = "cipher")]
        let mut c = supdb::StoreCipher::new(common::Gcm::new(&[0x5a; 32]), common::Gcm::new);
        // The cache the store reads its files through, where the run names
        // one: a few kilobytes is less than any store here holds, so every
        // read is of a chunk decrypted for it and given back behind it.
        #[cfg(feature = "cipher")]
        if let Some(bytes) = cipher_cache() {
            c = c.cache_bytes(bytes);
        }
        #[cfg(feature = "cipher")]
        {
            o.encryption = supdb::Encryption::Cipher(c);
            return o;
        }
    }
    o
}

/// `ZFUZZ_CIPHERCACHE`, or what the test running the range set.
fn cipher_cache() -> Option<u64> {
    match CIPHER_CACHE.get() {
        0 => env_u64("ZFUZZ_CIPHERCACHE"),
        n => Some(n),
    }
}

/// A handle on `z`, or none where the store refuses it as a store that
/// overwrites its puts refuses a claim with a put staged (`Db::reader`,
/// `Cfg::in_place`); any other refusal is the seed's failure.
fn claim(z: &Db, cfg: &Cfg) -> Result<Option<Reader>, String> {
    match z.reader() {
        Ok(h) => Ok(Some(h)),
        Err(e) if cfg.in_place && e.to_string().contains("nothing staged") => Ok(None),
        Err(e) => Err(format!("reader: {e}")),
    }
}

/// `Stats::tailed` for the partitions `db`, the store at `dir`, holds
/// now: those with a fence past a word, and the names its directory
/// holds partitions under that are shorter than their own
/// (`par-<id>-<sequence>-=<hash>.sup`), which a store of files has.
fn count_tailed(st: &mut Stats, db: &Db, dir: &std::path::Path) {
    st.tailed[0] += db
        .partition_ranges()
        .iter()
        .filter(|p| p.lo.len() > 16 || p.hi.as_ref().is_some_and(|h| h.len() > 16))
        .count() as u64;
    st.tailed[1] += std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("par-") && n.contains("-="))
                .count() as u64
        })
        .unwrap_or(0);
}

/// The shapes a key of a pool is drawn in.
const KEY_SHAPES: usize = 10;

fn key_pool(rng: &mut Rng, n: usize) -> Vec<Vec<u8>> {
    let mut set: BTreeSet<Vec<u8>> = BTreeSet::new();
    let shapes = 1 + rng.below(3);
    let allowed: Vec<usize> = switch("ZFUZZ_SHAPES")
        .and_then(|v| numbers(&v))
        .map(|l| l.into_iter().map(|n| n as usize).collect())
        .unwrap_or_else(|| (0..KEY_SHAPES).collect());
    let chosen: Vec<usize> = (0..shapes)
        .map(|_| allowed[rng.below(allowed.len())])
        .collect();
    while set.len() < n {
        let k: Vec<u8> = match chosen[rng.below(chosen.len())] {
            0 => format!("k{:05}", rng.below(100_000)).into_bytes(),
            1 => format!("{:016}", rng.below(1 << 40)).into_bytes(),
            2 => {
                let l = rng.below(40);
                (0..l).map(|_| b"ab"[rng.below(2)]).collect()
            }
            3 => {
                let l = rng.below(24);
                let mut v = vec![1u8];
                v.extend((0..l).map(|_| [0u8, 1, 0xfe, 0xff, b'a'][rng.below(5)]));
                v
            }
            4 => {
                let l = 15 + rng.below(3);
                (0..l).map(|_| b'0' + rng.below(10) as u8).collect()
            }
            5 => {
                let mut v = b"a-very-long-common-prefix-for-every-key-in-this-shape/".repeat(2);
                v.extend(format!("{:06}", rng.below(1_000_000)).bytes());
                v
            }
            6 => {
                if rng.chance(5) {
                    Vec::new()
                } else {
                    format!("{}", rng.below(1000)).into_bytes()
                }
            }
            7 => format!("user{:08}", rng.below(100_000_000)).into_bytes(),
            // Keys that agree for sixteen bytes, seventeen, sixty-four,
            // three hundred and eleven hundred -- past the 1,024 bytes a
            // fence was once held to -- and part in a short tail over the
            // bytes at the ends: a key that is the prefix alone, one that
            // is a prefix of the next, and tails that differ only in
            // length among them, so that a partition's fence is longer
            // than a word and a key ties with it there.
            8 => {
                let mut v = match rng.below(5) {
                    0 => b"sixteen bytes../".to_vec(),
                    1 => b"seventeen bytes./".to_vec(),
                    2 => {
                        b"https://example.com/a/path/of/sixty-four/bytes/shared/by/all/of/".to_vec()
                    }
                    3 => b"tenant-00000042/".repeat(19)[..300].to_vec(),
                    _ => b"tenant-00000042/".repeat(69)[..1100].to_vec(),
                };
                let l = rng.below(9);
                v.extend((0..l).map(|_| [0u8, 1, b'a', 0xfe, 0xff][rng.below(5)]));
                v
            }
            // Runs of `0xff`, of every length to past two words, most with
            // a few bytes after: keys no key sorts above but a longer one.
            _ => {
                let mut v = vec![0xffu8; rng.below(40)];
                let l = rng.below(7);
                v.extend((0..l).map(|_| [0u8, 0x7f, 0xfe, 0xff][rng.below(4)]));
                v
            }
        };
        set.insert(k);
    }
    set.into_iter().collect()
}

fn value(rng: &mut Rng, step: u64, big: bool) -> Vec<u8> {
    match rng.below(24) {
        0 => Vec::new(),
        1..=9 => format!("v{step}-{}", "x".repeat(rng.below(60))).into_bytes(),
        10..=13 => (0..1 + rng.below(100))
            .map(|_| (rng.next() >> 24) as u8)
            .collect(),
        14..=17 => (rng.below(1 << 20) as u32).to_le_bytes().to_vec(),
        18 if big => (0..300 + rng.below(2700))
            .map(|_| (rng.next() >> 24) as u8)
            .collect(),
        19 => b"the quick brown fox jumps over the lazy dog 0123456789 "
            .repeat(2 + rng.below(8))
            .to_vec(),
        _ => format!("{:08}", rng.below(100_000_000)).into_bytes(),
    }
}

#[derive(Clone)]
enum Op {
    Append(Vec<u8>, Vec<u8>),
    Delete(Vec<u8>),
    Put(Vec<u8>, Vec<u8>),
}

fn apply(model: &mut Model, op: &Op) {
    match op {
        Op::Append(k, v) => model.entry(k.clone()).or_default().push(v.clone()),
        Op::Delete(k) => {
            model.entry(k.clone()).or_default().clear();
        }
        Op::Put(k, v) => {
            let e = model.entry(k.clone()).or_default();
            e.clear();
            e.push(v.clone());
        }
    }
}

thread_local! {
    /// The seed's record, for the reason `STEP` is kept: a check that fails
    /// is far from the loop that made the writes it is about.
    static LOG: std::cell::RefCell<Log> = std::cell::RefCell::new(Log::default());
}

/// What a seed did, in the order it did it. Every entry but the counts is
/// a function of the draws, so the record is the same in every run of a
/// seed, whatever the schedule did in it.
#[derive(Default)]
struct Log {
    recs: Vec<Rec>,
    /// Keys whose history a failure has printed: a seed stops at the step
    /// a check failed at, so every check that finds the key wrong after the
    /// first would print the same history.
    shown: BTreeSet<Vec<u8>>,
}

/// One entry of the record, at the step it was made: -1 before the steps
/// and the seed's `ops` in the final check.
enum Rec {
    /// A write staged to both stores.
    Write { step: i64, op: Op },
    /// The writes staged since the last `Commit` or `Lost` taken into the
    /// model: both stores' commits (`how` "commit"), or the commit a clean
    /// close makes ("close").
    Commit {
        step: i64,
        how: &'static str,
        counts: Counts,
    },
    /// The staged writes dropped by a crash.
    Lost { step: i64 },
    /// The staged writes dropped with both stores open (`ZFUZZ_ROLLBACK`):
    /// by a rollback, a failed commit or a refused write, as `how` says.
    Dropped { step: i64, how: &'static str },
    /// Anything else that changes the stores' shape or reads them whole:
    /// `what` begins with `check` at a full check, whose line in a key's
    /// history carries the model's value there, and with `reopen` at a
    /// reopen, whose stores count from zero.
    Event {
        step: i64,
        what: String,
        counts: Counts,
    },
}

/// Both stores' counts at an entry, `z` then `r`, under `COUNT_NAMES`.
type Counts = [[u64; 10]; 2];

/// Seals joined, partition merges landed, merges planned, pieces promoted,
/// manifests published, WAL rotations, directory barriers made for the
/// temp names of runs of ordered ingest -- at most one a run, and none for
/// a run whose name a rotation carried, so not a count of the runs -- then
/// whether a run of ordered ingest is open, which a burst's keys go to only
/// where the memtable was empty, and the partitions and the pieces
/// standing.
const COUNT_NAMES: [&str; 10] = [
    "seals",
    "merges",
    "plans",
    "promotions",
    "manifests",
    "rotations",
    "run-names",
    "run-open",
    "partitions",
    "pieces",
];

/// A store's counts: atomic loads, a field of the writer's, and the levels
/// under the writer's own pin, as any of its reads takes it. Nothing here
/// takes the upkeep home or draws, so a seed's schedule and stream are
/// what they were without the record.
fn counts_of(d: &Db) -> [u64; 10] {
    let w = d.seal_waits();
    let (parts, pieces) = d.levels();
    [
        w.joins,
        w.merges,
        w.plans,
        d.promotions().0,
        w.publishes,
        w.wal_rotations,
        w.run_names,
        u64::from(d.runs_unsynced().0.is_some()),
        parts as u64,
        pieces as u64,
    ]
}

// -- power cuts ---------------------------------------------------------------

/// Whether a seed's crashes are power cuts through the tests' file layer
/// (`tests/cutfs`): on Linux, unless `ZFUZZ_POWER=0`.
fn power_on() -> bool {
    cfg!(target_os = "linux") && switch("ZFUZZ_POWER").as_deref() != Some("0")
}

/// The steps of the file layer past an arming at which a cut may come,
/// a draw below this.
#[cfg(target_os = "linux")]
const POWER_SPAN: usize = 400;

/// A seed's power cuts: the layer's watch over both stores' directories,
/// the model after every commit since the last state a returned call
/// promised (`floor` among them), and a generator of the cuts' own, so
/// that no draw of the seed's moves.
#[cfg(target_os = "linux")]
struct Power {
    s: cutfs::Session,
    hist: Vec<Model>,
    floor: usize,
    always: bool,
    /// Under `EveryN(n)`, n: a commit that finds n standing unsynced syncs
    /// them, and nothing leaves more, so once a commit returns every
    /// commit through n - 1 before it is on the device (`power_commit`).
    every: usize,
    /// The model's index after each of the last commits of both stores the
    /// policy counts, in a run no other kind of commit broke.
    recent: Vec<usize>,
    /// The segment since the last arming ends in a plain drop of both
    /// stores and no cut: drawn by the cuts' own generator at the arming,
    /// so that no cut is armed in it (`power_arm`).
    drop_drawn: bool,
    /// The log held in the process (`SyncPolicy::Explicit`), whose drop
    /// writes out what it holds: half its segments drawn to drop.
    held: bool,
    /// And whose log has frames, which a drop keeps: the first reopen is a
    /// drop over commits held.
    owes_drop: bool,
    /// Whether a write of the staged batch was made while a store's live
    /// table was shared (`power_beside_shared`).
    beside_shared: bool,
    rng: Rng,
}

#[cfg(target_os = "linux")]
thread_local! {
    static POWER: std::cell::RefCell<Option<Power>> = const { std::cell::RefCell::new(None) };
}

/// The watch begun over a seed's two directories, before either store is
/// made.
#[cfg(target_os = "linux")]
fn power_begin(roots: &[&std::path::Path], cfg: &Cfg, seed: u64) {
    let sync = cfg.sync;
    let p = Power {
        s: cutfs::watch(roots),
        hist: vec![Model::new()],
        floor: 0,
        always: sync == SyncPolicy::Always,
        every: match sync {
            SyncPolicy::EveryN(n) => n.max(1) as usize,
            _ => 0,
        },
        recent: Vec::new(),
        drop_drawn: false,
        held: sync == SyncPolicy::Explicit,
        owes_drop: held_with_frames(cfg),
        beside_shared: false,
        rng: Rng::new(seed ^ 0x5AA2_E0D3_0000_0005),
    };
    POWER.with_borrow_mut(|x| *x = Some(p));
}

/// The watch ended, at a seed's end however it ends.
fn power_end() {
    #[cfg(target_os = "linux")]
    POWER.with_borrow_mut(|x| *x = None);
}

/// The next cut armed at a drawn step past the layer's count.
fn power_arm() {
    #[cfg(target_os = "linux")]
    POWER.with_borrow_mut(|x| {
        if let Some(p) = x.as_mut() {
            // A share of the segments end in a plain drop instead, at the
            // next reopen that is no close: no cut is armed in them.
            p.drop_drawn = p.rng.chance(if p.held { 50 } else { 25 }) || p.owes_drop;
            if !p.drop_drawn {
                let at = p.s.steps() + 1 + p.rng.below(POWER_SPAN) as u64;
                p.s.cut_at(at);
            }
        }
    });
}

/// Whether a seed holds its log in the process with frames, whose drop
/// keeps every commit held.
#[cfg(target_os = "linux")]
fn held_with_frames(c: &Cfg) -> bool {
    matches!(c.sync, SyncPolicy::Explicit) && c.held_frames
}

/// Whether the seed owes a drop over commits held (`Power::owes_drop`).
fn power_owes_drop() -> bool {
    #[cfg(target_os = "linux")]
    return POWER.with_borrow(|x| x.as_ref().is_some_and(|p| p.owes_drop));
    #[cfg(not(target_os = "linux"))]
    false
}

/// The stores dropped with commits held: owed no more (`Power::owes_drop`).
fn power_dropped_held() {
    #[cfg(target_os = "linux")]
    POWER.with_borrow_mut(|x| {
        if let Some(p) = x.as_mut() {
            p.owes_drop = false;
        }
    });
}

/// Whether this segment was drawn to end in a plain drop (`power_arm`).
fn power_drop_drawn() -> bool {
    #[cfg(target_os = "linux")]
    return POWER.with_borrow(|x| x.as_ref().is_some_and(|p| p.drop_drawn));
    #[cfg(not(target_os = "linux"))]
    false
}

/// A commit both stores answered: the model after it kept, and promised
/// where the policy syncs every commit and both returned before the cut.
fn power_mark(model: &Model) {
    #[cfg(target_os = "linux")]
    POWER.with_borrow_mut(|x| {
        if let Some(p) = x.as_mut() {
            if p.hist.last() != Some(model) {
                p.hist.push(model.clone());
            }
            if p.always && !p.s.taken() {
                p.floor = p.hist.len() - 1;
            }
            // A commit the window does not count: the run starts again.
            p.recent.clear();
        }
    });
    #[cfg(not(target_os = "linux"))]
    let _ = model;
}

/// The staged batch, committed, taken into the model. Where a write of it
/// may have gone into a shared live table (`power_beside_shared`), the model
/// after each of its writes is a state a cut may leave: the write landed as
/// it was made, and a table frozen in the middle of the batch is sealed with
/// the part of it that it holds.
fn land(model: &mut Model, staged: &mut Vec<Op>) {
    #[cfg(target_os = "linux")]
    let split = POWER.with_borrow_mut(|x| {
        x.as_mut()
            .is_some_and(|p| std::mem::take(&mut p.beside_shared))
    });
    for op in staged.drain(..) {
        apply(model, &op);
        #[cfg(target_os = "linux")]
        if split {
            POWER.with_borrow_mut(|x| {
                let hist = &mut x.as_mut().expect("asked above").hist;
                if hist.last() != Some(model) {
                    hist.push(model.clone());
                }
            });
        }
    }
}

/// Writes of the batch are about to be made on both stores: noted where
/// either's live table is shared, whose writes land as they are made
/// (`land`).
fn power_beside_shared(z: &Db, r: &Db) {
    #[cfg(target_os = "linux")]
    if z.live_shared() || r.live_shared() {
        POWER.with_borrow_mut(|x| {
            if let Some(p) = x.as_mut() {
                p.beside_shared = true;
            }
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (z, r);
}

/// A commit both stores made by the plain path, which the policy counts
/// alike in each (`Power::every`): as `power_mark`, and under `EveryN(n)`
/// the floor moved to the commit n - 1 before it, once n stand in a run.
/// A commit of an empty batch is in no run: the policy counts batches, and
/// a store whose ordered run is live commits nothing for an empty one,
/// where a count of it promised a commit one batch before its store's
/// sync (seed 1236 under a cipher).
fn power_commit(model: &Model, empty: bool) {
    #[cfg(target_os = "linux")]
    POWER.with_borrow_mut(|x| {
        if let Some(p) = x.as_mut() {
            if p.hist.last() != Some(model) {
                p.hist.push(model.clone());
            }
            if p.always && !p.s.taken() {
                p.floor = p.hist.len() - 1;
            }
            if p.every > 0 && !empty && !p.s.taken() {
                p.recent.push(p.hist.len() - 1);
                if p.recent.len() > p.every {
                    p.recent.remove(0);
                }
                if p.recent.len() == p.every {
                    p.floor = p.floor.max(p.recent[0]);
                }
            }
        }
    });
    #[cfg(not(target_os = "linux"))]
    let _ = (model, empty);
}

/// A `sync`, a `flush` or a close that both stores answered: everything
/// committed before it promised, where both returned before the cut.
fn power_promise(model: &Model) {
    #[cfg(target_os = "linux")]
    POWER.with_borrow_mut(|x| {
        if let Some(p) = x.as_mut() {
            if p.hist.last() != Some(model) {
                p.hist.push(model.clone());
            }
            if !p.s.taken() {
                p.floor = p.hist.len() - 1;
            }
        }
    });
    #[cfg(not(target_os = "linux"))]
    let _ = model;
}

/// Both stores taken back to `model`, a state they held before, by a
/// failure answered and a reopen that no cut came before: the states after
/// it are none a cut from here on may leave.
fn power_back(model: &Model) {
    #[cfg(target_os = "linux")]
    POWER.with_borrow_mut(|x| {
        if let Some(p) = x.as_mut() {
            if !p.s.taken() {
                let at = p.hist.iter().rposition(|m| m == model);
                p.hist.truncate(at.expect("a state the stores held") + 1);
                p.floor = p.floor.min(p.hist.len() - 1);
            }
            p.recent.clear();
        }
    });
    #[cfg(not(target_os = "linux"))]
    let _ = model;
}

/// Whether the seed's cut has been taken.
fn power_taken() -> bool {
    #[cfg(target_os = "linux")]
    return POWER.with_borrow(|x| x.as_ref().is_some_and(|p| p.s.taken()));
    #[cfg(not(target_os = "linux"))]
    false
}

/// A draw of the cuts' own generator.
fn power_chance(pct: usize) -> bool {
    #[cfg(target_os = "linux")]
    return POWER.with_borrow_mut(|x| x.as_mut().is_some_and(|p| p.rng.chance(pct)));
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pct;
        false
    }
}

/// The cut taken where none came yet, the stores gone, and the state it
/// leaves laid in their directories, dropped or torn by the cuts' draw:
/// the mode, the step it came before and the layer's trail of steps.
fn power_lay(z: Db, r: Db) -> (String, Vec<String>) {
    #[cfg(target_os = "linux")]
    return POWER.with_borrow_mut(|x| {
        let p = x.as_mut().expect("a seed with power cuts");
        p.s.cut_now();
        let at = p.s.cut_step();
        // The trail to the cut, whose state is the one laid, however far
        // the stores ran past it.
        let mut trail = p.s.cut_trail().expect("the cut is taken");
        trail.push(format!(
            "(the cut; the stores ran on to step {})",
            p.s.steps()
        ));
        drop(z);
        drop(r);
        let mode = if p.rng.chance(50) {
            cutfs::Mode::Drop
        } else {
            cutfs::Mode::Tear(p.rng.next())
        };
        p.s.restore(mode);
        (format!("{mode:?} before step {at:?}"), trail)
    });
    #[cfg(not(target_os = "linux"))]
    {
        drop(z);
        drop(r);
        (String::new(), Vec::new())
    }
}

/// Which model since the last promise a store reopened after a cut holds:
/// the newest it equals, at or past the promised one.
fn power_which(got: &Model) -> Result<usize, (usize, usize)> {
    #[cfg(target_os = "linux")]
    return POWER.with_borrow(|x| {
        let p = x.as_ref().expect("a seed with power cuts");
        (p.floor..p.hist.len())
            .rev()
            .find(|&k| live(&p.hist[k]) == *got)
            .ok_or((p.floor, p.hist.len()))
    });
    #[cfg(not(target_os = "linux"))]
    {
        let _ = got;
        Err((0, 0))
    }
}

/// The model at `k`, which both stores now hold, as the start of the next
/// stretch.
fn power_settle(k: usize) -> Model {
    #[cfg(target_os = "linux")]
    return POWER.with_borrow_mut(|x| {
        let p = x.as_mut().expect("a seed with power cuts");
        let m = p.hist[k].clone();
        p.hist = vec![m.clone()];
        p.floor = 0;
        p.recent.clear();
        m
    });
    #[cfg(not(target_os = "linux"))]
    {
        let _ = k;
        Model::new()
    }
}

/// The count of models kept since the last promise.
fn power_len() -> usize {
    #[cfg(target_os = "linux")]
    return POWER.with_borrow(|x| x.as_ref().map_or(0, |p| p.hist.len()));
    #[cfg(not(target_os = "linux"))]
    0
}

/// The models a cut's reopen could have held, for a failure's line.
fn power_hist(k: usize) -> Model {
    #[cfg(target_os = "linux")]
    return POWER.with_borrow(|x| x.as_ref().map(|p| p.hist[k].clone()).unwrap_or_default());
    #[cfg(not(target_os = "linux"))]
    {
        let _ = k;
        Model::new()
    }
}

/// `d`, which holds `from`, brought to `to` by one batch: every key whose
/// values differ deleted and its values appended again.
fn bring(d: &mut Db, from: &Model, to: &Model) -> supdb::Result<()> {
    let keys: BTreeSet<&Vec<u8>> = from.keys().chain(to.keys()).collect();
    for k in keys {
        let (a, b) = (from.get(k), to.get(k));
        let (a, b) = (
            a.map(|v| v.as_slice()).unwrap_or(&[]),
            b.map(|v| v.as_slice()).unwrap_or(&[]),
        );
        if a != b {
            d.delete(k);
            for v in b {
                d.append(k, v);
            }
        }
    }
    d.commit()?;
    d.sync()
}

fn note(rec: Rec) {
    LOG.with_borrow_mut(|l| l.recs.push(rec));
}

fn note_commit(how: &'static str, z: &Db, r: &Db) {
    let counts = [counts_of(z), counts_of(r)];
    note(Rec::Commit {
        step: STEP.get(),
        how,
        counts,
    });
}

fn note_event(what: impl Into<String>, z: &Db, r: &Db) {
    let counts = [counts_of(z), counts_of(r)];
    note(Rec::Event {
        step: STEP.get(),
        what: what.into(),
        counts,
    });
}

/// Both stores' shared tables installed and left, and closed by their
/// scans, into the seed's counts (`Stats::share`).
fn count_share(st: &mut Stats, z: &Db, r: &Db) {
    st.z_shared += z.share_counts()[0];
    for d in [z, r] {
        for (a, b) in st.share.iter_mut().zip(d.share_counts()) {
            *a += b;
        }
        for (a, b) in st.share[4..].iter_mut().zip([
            d.stats().reader.share_closed,
            d.stats().reader.share_settled,
        ]) {
            *a += b;
        }
    }
}

/// One write through the handle `h` of the store `d`: asked of the
/// writer's commit wherever the table refuses it, the one writer's table
/// to ask for a shared one and a shared one that is full to be frozen.
fn handle_write(d: &mut Db, h: &Reader, op: &Op) -> supdb::Result<()> {
    for _ in 0..16 {
        let done = match op {
            Op::Append(k, v) => h.append(k, v)?,
            Op::Delete(k) => h.delete(k)?,
            Op::Put(k, v) => h.put(k, v)?,
        };
        if done {
            return Ok(());
        }
        d.commit()?;
    }
    Err(std::io::Error::other("a handle's write refused past every commit").into())
}

/// Under `ZFUZZ_SHARE`, one conditional write made on both stores over one
/// key of the pool, drawn from `rng`, a generator of its own: the writer's
/// (`Db::put_if`, `Db::delete_if`), a transaction's of one to three
/// operations (`Txn::put_if`, `Txn::delete_if`), or, beside a handle, the
/// handle's (`Reader::put_if`, `Reader::delete_if`) or its
/// read-modify-write (`Reader::rmw`). The condition is drawn against the
/// key's values as the write sees them -- the writer's the model with the
/// staged batch over it, a transaction's that with its own operations over
/// it, a handle's what is committed, the batch committed first as a
/// handle's write commits it -- and each store's answer is held to the
/// model's, a read-modify-write's values to the model's values. A write the
/// model says applies is taken into it as the plain write is.
// The seed's state the write reads and changes, each part as the loop
// holds it.
#[allow(clippy::too_many_arguments)]
fn cond_write(
    rng: &mut Rng,
    pool: &[Vec<u8>],
    step: u64,
    big: bool,
    (z, r): (&mut Db, &mut Db),
    model: &mut Model,
    staged: &mut Vec<Op>,
    writers: Option<&(Reader, Reader)>,
    cond: &mut [u64; 7],
    fails: &mut Vec<String>,
) -> Result<(), String> {
    let handles = writers.filter(|_| rng.chance(40));
    if let Some((wz, wr)) = handles {
        // A handle's write is no part of a batch.
        commit_both(z, r, model, staged)?;
        if rng.chance(25) {
            let k = pool[rng.below(pool.len())].clone();
            let v = cond_value(rng, step, big);
            let want = model.get(&k).cloned().unwrap_or_default();
            for (name, d, h) in [("z", &mut *z, wz), ("r", &mut *r, wr)] {
                let got = handle_rmw(d, h, &k, &v).map_err(|e| format!("{name} rmw: {e}"))?;
                if got != want {
                    fail(
                        fails,
                        format!(
                            "{name} handle's read-modify-write of key {}: {}: read {} values, the model {}",
                            show(&k),
                            shape(&got, &want),
                            got.len(),
                            want.len()
                        ),
                    );
                }
            }
            cond[6] += 1;
            taken(Op::Put(k, v), z, r, model);
            return Ok(());
        }
        let (op, expect) = cond_draw(rng, pool, step, big, model);
        let want = newest(model, op_key(&op)) == expect.as_deref();
        let got = [
            handle_cond(z, wz, &op, expect.as_deref()).map_err(|e| format!("z handle's: {e}"))?,
            handle_cond(r, wr, &op, expect.as_deref()).map_err(|e| format!("r handle's: {e}"))?,
        ];
        cond_answer("a handle's", &op, expect.as_deref(), want, got, fails);
        cond[4 + usize::from(!want)] += 1;
        if want {
            taken(op, z, r, model);
        }
        return Ok(());
    }
    // The writer's and a transaction's see the staged batch.
    power_beside_shared(z, r);
    let mut dirty = model.clone();
    for op in staged.iter() {
        apply(&mut dirty, op);
    }
    if rng.chance(70) {
        let (op, expect) = cond_draw(rng, pool, step, big, &dirty);
        let want = newest(&dirty, op_key(&op)) == expect.as_deref();
        let mut got = [false; 2];
        for (g, d) in got.iter_mut().zip([&mut *z, &mut *r]) {
            *g = match &op {
                Op::Put(k, v) => d.put_if(k, expect.as_deref(), v),
                Op::Delete(k) => d.delete_if(k, expect.as_deref()),
                Op::Append(..) => unreachable!("a conditional write puts or deletes"),
            }
            .map_err(|e| format!("the writer's conditional write: {e}"))?;
        }
        cond_answer("the writer's", &op, expect.as_deref(), want, got, fails);
        cond[usize::from(!want)] += 1;
        if want {
            note(Rec::Write {
                step: STEP.get(),
                op: op.clone(),
            });
            staged.push(op);
        }
        return Ok(());
    }
    let (mut tz, mut tr) = (z.begin(), r.begin());
    let mut applied = Vec::new();
    for _ in 0..1 + rng.below(3) {
        let (op, expect) = cond_draw(rng, pool, step, big, &dirty);
        let want = newest(&dirty, op_key(&op)) == expect.as_deref();
        let mut got = [false; 2];
        for (g, t) in got.iter_mut().zip([&mut tz, &mut tr]) {
            *g = match &op {
                Op::Put(k, v) => t.put_if(k, expect.as_deref(), v),
                Op::Delete(k) => t.delete_if(k, expect.as_deref()),
                Op::Append(..) => unreachable!("a conditional write puts or deletes"),
            }
            .map_err(|e| format!("a transaction's conditional write: {e}"))?;
        }
        cond_answer("a transaction's", &op, expect.as_deref(), want, got, fails);
        cond[2 + usize::from(!want)] += 1;
        if want {
            apply(&mut dirty, &op);
            applied.push(op);
        }
    }
    tz.commit()
        .map_err(|e| format!("commit z's transaction: {e}"))?;
    tr.commit()
        .map_err(|e| format!("commit r's transaction: {e}"))?;
    // The transaction's commit is the writer's: the staged batch and the
    // transaction's operations after it.
    for op in applied {
        note(Rec::Write {
            step: STEP.get(),
            op: op.clone(),
        });
        staged.push(op);
    }
    land(model, staged);
    power_mark(model);
    note_commit("transaction", z, r);
    Ok(())
}

/// A conditional write's key, its operation and the condition it is made
/// on, drawn against `view`, the key's values as the write sees them: the
/// newest of them, which the write applies on, or another, which it is
/// refused on unless it equals the newest -- no value, the empty value, the
/// value before the newest (the read a lost update was made over), or a
/// fresh one.
fn cond_draw(
    rng: &mut Rng,
    pool: &[Vec<u8>],
    step: u64,
    big: bool,
    view: &Model,
) -> (Op, Option<Vec<u8>>) {
    let k = pool[rng.below(pool.len())].clone();
    let vals = view.get(&k).map_or(&[][..], Vec::as_slice);
    let expect = match rng.below(10) {
        0..=5 => vals.last().cloned(),
        6 => None,
        7 => Some(Vec::new()),
        8 if vals.len() >= 2 => Some(vals[vals.len() - 2].clone()),
        _ => Some(value(rng, step, big)),
    };
    let op = if rng.chance(25) {
        Op::Delete(k)
    } else {
        Op::Put(k, cond_value(rng, step, big))
    };
    (op, expect)
}

/// A conditional put's value: half of one length, so that a put meets a
/// put's value it overwrites where it lies.
fn cond_value(rng: &mut Rng, step: u64, big: bool) -> Vec<u8> {
    if rng.chance(50) {
        format!("{:08}", rng.below(100_000_000)).into_bytes()
    } else {
        value(rng, step, big)
    }
}

/// The newest of `k`'s values in `m`, none where it holds none.
fn newest<'a>(m: &'a Model, k: &[u8]) -> Option<&'a [u8]> {
    m.get(k).and_then(|v| v.last()).map(Vec::as_slice)
}

/// A handle's write the model applied, taken into it as `handle_write`'s
/// is: the write recorded and committed.
fn taken(op: Op, z: &Db, r: &Db, model: &mut Model) {
    note(Rec::Write {
        step: STEP.get(),
        op: op.clone(),
    });
    apply(model, &op);
    power_mark(model);
    note_commit("commit", z, r);
}

/// A conditional write's answers, `z`'s and `r`'s, held to the model's.
fn cond_answer(
    who: &str,
    op: &Op,
    expect: Option<&[u8]>,
    want: bool,
    got: [bool; 2],
    fails: &mut Vec<String>,
) {
    if got == [want; 2] {
        return;
    }
    let said = |a: bool| if a { "applied" } else { "refused" };
    let kind = match op {
        Op::Put(..) => "put",
        Op::Delete(_) => "delete",
        Op::Append(..) => "append",
    };
    fail(
        fails,
        format!(
            "{who} conditional {kind} of key {} on {}: z {}, r {}, the model {}",
            show(op_key(op)),
            expect.map_or("no value".to_string(), |e| format!(
                "a value of {} bytes",
                e.len()
            )),
            said(got[0]),
            said(got[1]),
            said(want)
        ),
    );
}

/// A handle's conditional write, made again past the writer's commit where
/// the live table is full, as `handle_write` makes a plain one: whether it
/// applied.
fn handle_cond(d: &mut Db, h: &Reader, op: &Op, expect: Option<&[u8]>) -> supdb::Result<bool> {
    for _ in 0..16 {
        let done = match op {
            Op::Put(k, v) => h.put_if(k, expect, v)?,
            Op::Delete(k) => h.delete_if(k, expect)?,
            Op::Append(..) => unreachable!("a conditional write puts or deletes"),
        };
        match done {
            supdb::CondWrite::Applied => return Ok(true),
            supdb::CondWrite::Refused => return Ok(false),
            supdb::CondWrite::Full => d.commit()?,
        }
    }
    Err(std::io::Error::other("a handle's conditional write refused past every commit").into())
}

/// A handle's read-modify-write, made again past the writer's commit where
/// the live table is full: the values it read, the read its put was made
/// over.
fn handle_rmw(d: &mut Db, h: &Reader, k: &[u8], v: &[u8]) -> supdb::Result<Vec<Vec<u8>>> {
    for _ in 0..16 {
        let mut got = Vec::new();
        if h.rmw(k, v, common::vf(&mut |x| got.push(x.to_vec())))? {
            return Ok(got);
        }
        d.commit()?;
    }
    Err(std::io::Error::other("a handle's read-modify-write refused past every commit").into())
}

/// A write of the log that failed behind a commit is answered by the next,
/// which commits nothing of its own: `staged` made again, and dropped.
fn answered_once(d: &mut Db, staged: &[Op]) -> Result<(), String> {
    for op in staged {
        make(op, d);
    }
    match d.commit() {
        Err(e) if e.to_string().contains("injected") => Ok(()),
        other => Err(format!(
            "a log write that failed behind a commit was answered by the next as {other:?}"
        )),
    }
}

/// `ZFUZZ_ROLLBACK`: what is staged dropped on both stores, one of three
/// ways, and counted in `rolled` (`Stats::rolled`). The model takes
/// nothing, except where a commit made to fail answered `Ok` on a store
/// whose batch went past the log: then the store that failed stages the
/// batch again and commits it, and the model takes it. Whether the batch
/// dropped was of a run of ordered ingest made for it, and not the staged
/// one.
fn drop_batch(
    rng: &mut Rng,
    (z, r): (&mut Db, &mut Db),
    model: &mut Model,
    staged: &mut Vec<Op>,
    rolled: &mut [u64; 5],
    always: bool,
) -> Result<bool, String> {
    let dropped = |z: &Db, r: &Db| z.seal_waits().batches_dropped + r.seal_waits().batches_dropped;
    let was = dropped(z, r);
    let way = rng.below(if always { 4 } else { 3 });
    match way {
        // A commit of nothing writes no frames to fail: with a sync due, the
        // write a failure would meet is the header's chaining on the way to
        // it (`Wal::chain`), which the store keeps rather than puts back.
        1 if staged.is_empty() => {
            z.rollback().map_err(|e| format!("rollback z: {e}"))?;
            r.rollback().map_err(|e| format!("rollback r: {e}"))?;
        }
        0 => {
            z.rollback().map_err(|e| format!("rollback z: {e}"))?;
            r.rollback().map_err(|e| format!("rollback r: {e}"))?;
            staged.clear();
            note(Rec::Dropped {
                step: STEP.get(),
                how: "rollback",
            });
            rolled[0] += 1;
        }
        1 => {
            let after = rng.below(40);
            let mut ok = [false; 2];
            for (i, d) in [&mut *z, &mut *r].into_iter().enumerate() {
                // A batch staged for an open run of ordered ingest goes to
                // the run's file, whose write is failed with the log's: the
                // commit it is made in answers it under every policy.
                let run = always && d.run_attends().is_some();
                if run {
                    d.fail_next_run_write();
                }
                d.fail_next_wal_write(after);
                let res = d.commit();
                // A commit that wrote nothing to the log left the seam
                // armed for a write that is no part of this.
                let armed = d.fail_no_wal_write();
                let run_took = run && !d.fail_no_run_write();
                if run_took {
                    if res.is_ok() {
                        return Err(
                            "a run's write failed under its commit, which answered Ok".into()
                        );
                    }
                    rolled[4] += 1;
                }
                match res {
                    Ok(()) => {
                        ok[i] = true;
                        // A write made behind the commit took the failure
                        // (a held log's spill): the batch is committed,
                        // and the next commit answers it once and commits
                        // nothing of its own, here the same batch staged
                        // again, which the model does not take a second
                        // time.
                        if !armed {
                            answered_once(d, staged)?;
                        }
                    }
                    Err(e) if e.to_string().contains("injected") => {
                        // The run's write was the commit's, and the run
                        // closed behind it: the header that says what the
                        // log stands past took the log's failure, which
                        // the next commit answers as above.
                        if run_took && !armed {
                            answered_once(d, staged)?;
                        }
                    }
                    Err(e) => return Err(format!("a commit under a failed log write: {e}")),
                }
            }
            if ok[0] != ok[1] {
                for (i, d) in [&mut *z, &mut *r].into_iter().enumerate() {
                    if !ok[i] {
                        for op in staged.iter() {
                            make(op, d);
                        }
                        d.commit().map_err(|e| {
                            format!("the batch staged again after a failed commit: {e}")
                        })?;
                    }
                }
            }
            if ok[0] || ok[1] {
                land(model, staged);
                power_mark(model);
                note_commit("commit", z, r);
            } else {
                staged.clear();
                note(Rec::Dropped {
                    step: STEP.get(),
                    how: "failed commit",
                });
            }
            rolled[1] += u64::from(!(ok[0] && ok[1]));
        }
        3 => {
            // A run of ordered ingest made on purpose: what is staged
            // committed, a key above every key committed into a run, and
            // the write of the next batch of the run failed, under
            // every policy: the commit the write is made in answers it,
            // the batch is dropped and the store goes on
            // (`Db::unwrite_run_batch`).
            commit_both(z, r, model, staged)?;
            // A run opens over a live table that holds nothing.
            z.seal().map_err(|e| format!("seal z before a run: {e}"))?;
            r.seal().map_err(|e| format!("seal r before a run: {e}"))?;
            let n = RUN_KEY.with(|c| {
                let v = c.get();
                c.set(v + 2);
                v
            });
            let key = |i: u64| {
                let mut k = vec![0xff; 4];
                k.extend_from_slice(b"run");
                k.extend_from_slice(&(n + i).to_be_bytes());
                k
            };
            for d in [&mut *z, &mut *r] {
                d.append(&key(0), b"kept");
            }
            staged.push(Op::Append(key(0), b"kept".to_vec()));
            commit_both(z, r, model, staged)?;
            let mut took = [false; 2];
            for (i, d) in [&mut *z, &mut *r].into_iter().enumerate() {
                d.append(&key(1), b"dropped");
                let run = d.run_attends().is_some();
                if run {
                    d.fail_next_run_write();
                }
                let res = d.commit();
                let t = run && !d.fail_no_run_write();
                match res {
                    Err(e) if t && e.to_string().contains("injected") => took[i] = true,
                    Ok(()) if !t => {}
                    other => {
                        return Err(format!(
                            "a run's commit, its write failed {t}, answered {other:?}"
                        ))
                    }
                }
            }
            if took[0] != took[1] {
                for (i, d) in [&mut *z, &mut *r].into_iter().enumerate() {
                    if took[i] {
                        d.append(&key(1), b"dropped");
                        d.commit().map_err(|e| {
                            format!("the batch staged again after a run's failed write: {e}")
                        })?;
                    }
                }
            }
            if took[0] && took[1] {
                note(Rec::Dropped {
                    step: STEP.get(),
                    how: "a run's failed write",
                });
            } else {
                apply(model, &Op::Append(key(1), b"dropped".to_vec()));
                power_mark(model);
                note_commit("commit", z, r);
            }
            rolled[4] += u64::from(took[0] || took[1]);
        }
        _ => {
            let long = vec![b'k'; supdb::MAX_KEY_LEN + 1];
            let which = rng.below(4);
            for d in [&mut *z, &mut *r] {
                let answer = match which {
                    3 => {
                        let mut tx = d.begin();
                        tx.append(b"", b"x");
                        tx.put(&long, b"x");
                        tx.commit()
                    }
                    _ => {
                        match which {
                            0 => d.append(&long, b"x"),
                            1 => d.put(&long, b"x"),
                            _ => d.delete(&long),
                        }
                        d.commit()
                    }
                };
                match answer {
                    Err(e) if e.kind() == supdb::ErrorKind::Refused => {}
                    other => {
                        return Err(format!(
                            "a commit of a batch with a refused write answered {other:?}"
                        ))
                    }
                }
            }
            staged.clear();
            note(Rec::Dropped {
                step: STEP.get(),
                how: "refused write",
            });
            rolled[2] += 1;
        }
    }
    rolled[3] += dropped(z, r) - was;
    Ok(way == 3)
}

/// Both stores' commits, and the staged writes taken into the model.
/// What a call answers after a step of the segment work failed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    /// The failure, naming its step.
    It,
    /// `Ok`.
    Ok,
    /// Either: the failure where the segment work met it on its own turn
    /// and posted it for the writer, `Ok` where a call of the writer's met
    /// it and answered it.
    Either,
}

/// The answers the store gives after a step of the segment work a test
/// failed, kind by kind: the one place the fuzz holds them (`seal_step`).
/// The first call after the failure answers it, every call before that
/// answered `Ok`; the rows say what the calls after that one answer.
struct StepAnswers {
    /// The step, as its error names it: "a test failed this ...".
    step: &'static str,
    /// Whether a seal comes to it, or the next slot a flush writes.
    by_seal: bool,
    /// The first commit after the failure, with nothing staged, where no
    /// call answered it before: the segment work leaves a failure it met
    /// on its own turn for the writer, and a commit whose look came before
    /// it answers `Ok`.
    first_commit: Answer,
    /// A commit, with nothing staged, after one that answered.
    commit_after: Answer,
    /// A flush after the call that answered.
    flush_after: Answer,
    /// A settle after the call that answered.
    settle_after: Answer,
    /// A sync after them all.
    sync_after: Answer,
    /// A sync after them all, where the held log builds no frames: a
    /// flush, which a stopped queue answers.
    sync_after_frameless: Answer,
}

/// The kinds a test can fail (`Db::fail_next_seal_sync`,
/// `fail_next_seal_dir_sync`, `fail_next_landing`, `fail_next_slot_sync`).
/// Each is kept (`Db::lost`): from the call that first answers it, every
/// commit, flush, settle and sync answers it until the store is reopened,
/// a slot's sync as a seal's step. The first commit after the failure
/// answers it where the segment work met it on its own turn, and `Ok`
/// where its look came before it
/// (tests/durable.rs: a_commit_after_a_seal_failed_on_the_segment_works_turn_answers_it,
/// a_seal_whose_directory_fsync_failed_is_named_by_no_manifest).
const SEAL_STEPS: [StepAnswers; 4] = [
    StepAnswers {
        step: "seal's fsync",
        by_seal: true,
        first_commit: Answer::Either,
        commit_after: Answer::It,
        flush_after: Answer::It,
        settle_after: Answer::It,
        sync_after: Answer::It,
        sync_after_frameless: Answer::It,
    },
    StepAnswers {
        step: "seal's directory fsync",
        by_seal: true,
        first_commit: Answer::Either,
        commit_after: Answer::It,
        flush_after: Answer::It,
        settle_after: Answer::It,
        sync_after: Answer::It,
        sync_after_frameless: Answer::It,
    },
    StepAnswers {
        step: "landing",
        by_seal: true,
        first_commit: Answer::Either,
        commit_after: Answer::It,
        flush_after: Answer::It,
        settle_after: Answer::It,
        sync_after: Answer::It,
        sync_after_frameless: Answer::It,
    },
    StepAnswers {
        step: "manifest slot's fdatasync",
        by_seal: false,
        first_commit: Answer::Either,
        commit_after: Answer::It,
        flush_after: Answer::It,
        settle_after: Answer::It,
        sync_after: Answer::It,
        sync_after_frameless: Answer::It,
    },
];

/// What a failed step of the segment work left (`seal_step`).
struct SealStep {
    /// The kind failed, an index into `SEAL_STEPS`.
    kind: usize,
    /// Which of `z` and `r` came to the step.
    reached: [bool; 2],
    /// Which of `z` and `r` its reopen is to find at the flush ahead of
    /// the step's batch (`back`), the model being the batch's whole.
    back: [bool; 2],
    /// The model at the flush ahead.
    durable: Model,
    /// The step's batch: a delete of a key and a put of it.
    batch: [Op; 2],
}

/// One step of the segment work failed on `z` and on `r`, of a kind drawn
/// (of a seal's alone, where `of_seal`), over a batch of its own committed
/// after a flush, and answered as `SEAL_STEPS` says that kind is. Then a sync, so that what a policy left
/// unsynced is the log's before the stores are dropped. Where the held log
/// builds no frames (`frames` false) a sync is a flush and a drop keeps
/// what a drain covered alone: a store whose seal's step failed holds what
/// the flush ahead of the batch covered, and nothing after it is owed, so
/// the model is taken back there. A store whose manifest slot's fdatasync
/// failed holds what that slot names, which its reopen reads back, and no
/// slot after it: the batch where the slot covers it -- the flush's seal of
/// it -- and otherwise the flush's point, where the slot was another
/// publish's (a merge's, a promotion's), since with no frames a drain
/// leaves no slot owed its fdatasync.
/// Which slot took the failure is the store's last slot write, the failure
/// being kept, and is told per store (`SealStep::back`). Which of the two
/// stores came to the step: one that never did is reopened with the
/// failure armed, which the reopen drops. Nothing is staged when it
/// returns.
fn seal_step(
    rng: &mut Rng,
    (z, r): (&mut Db, &mut Db),
    model: &mut Model,
    staged: &mut Vec<Op>,
    pool: &[Vec<u8>],
    frames: bool,
    of_seal: bool,
) -> Result<SealStep, String> {
    let kind = loop {
        let kind = rng.below(SEAL_STEPS.len());
        if !of_seal || SEAL_STEPS[kind].by_seal {
            break kind;
        }
    };
    let row = &SEAL_STEPS[kind];
    let words = format!("a test failed this {}", row.step);
    // What is staged committed, and a flush: the point every store holds
    // whatever its policy, the one a store with no frames is taken back to.
    commit_both(z, r, model, staged)?;
    z.flush()
        .map_err(|e| format!("flush z ahead of a seal step: {e}"))?;
    r.flush()
        .map_err(|e| format!("flush r ahead of a seal step: {e}"))?;
    power_promise(model);
    let durable = model.clone();
    // Nothing older than the batch is in flight when the failure is armed:
    // the flush ahead can return with its own seal still landing, under a
    // background segment work where the held log builds frames, and that
    // seal met the arm on a store where it had not yet passed the step.
    // Waited for by the stores' counts, bounded.
    for (name, d) in [("z", &*z), ("r", &*r)] {
        common::wait_for(
            &format!("{name}: no seal in flight after the flush ahead of a seal step"),
            || !d.in_flight().0 && d.frozen_tables() == 0,
        );
    }
    // Each store's last manifest slot write from here, of which the one a
    // slot's failed fdatasync is for is the last: none follows a failure
    // kept, and one written before the watch covers no commit after it.
    let last: [std::sync::Arc<std::sync::Mutex<Option<SlotWrite>>>; 2] = Default::default();
    for (d, last) in [&*z, &*r].into_iter().zip(&last) {
        let last = last.clone();
        d.watch_slot_writes(Some(std::sync::Arc::new(move |w: &SlotWrite| {
            *last.lock().unwrap_or_else(|e| e.into_inner()) = Some(*w);
        })));
    }
    let before = [z.next_seq(), r.next_seq()];
    // A key deleted and then put, which a seal takes from the table and no
    // run holds: a put alone of a key above the store's greatest would go to
    // a run's file, which the reopen finds whatever step a seal failed at.
    let k = pool[rng.below(pool.len())].clone();
    let v = format!("seal step {}", STEP.get()).into_bytes();
    let batch = [Op::Delete(k.clone()), Op::Put(k, v)];
    // The batch's seal, on either store, is held before it writes anything
    // until the failure is armed on both: committed with the arm after it
    // and no hold, a background seal of the batch passed the step on one
    // store before its arm (seeds 1014052 of `rollback`, 1023827 of
    // `cipher-rollback`). The arm comes after the commit, so that a slot
    // another publish writes meanwhile does not answer the commit itself.
    // The hold lifts itself at its bound, which a writer that waited on
    // the held seal would meet, and says so.
    let bound = std::time::Duration::from_secs(120);
    let deadline = std::time::Instant::now() + bound;
    z.hold_seal_landing_until(deadline);
    r.hold_seal_landing_until(deadline);
    let let_go = |z: &Db, r: &Db| -> Result<(), String> {
        z.hold_seal_landing(false);
        r.hold_seal_landing(false);
        match [z.seal_landing_hold_expired(), r.seal_landing_hold_expired()] {
            [false, false] => Ok(()),
            e => Err(format!(
                "the hold of a seal step's batch lifted itself at its bound {bound:?}, z and r: {e:?}"
            )),
        }
    };
    for op in &batch {
        write(op.clone(), staged, z, r);
    }
    if let Err(e) = commit_both(z, r, model, staged) {
        let_go(z, r)?;
        return Err(e);
    }
    let after = [z.next_seq(), r.next_seq()];
    for (name, d) in [("z", &*z), ("r", &*r)] {
        if d.runs_unsynced().0.is_some() {
            let_go(z, r)?;
            return Err(format!("{name}: a run holds a seal step's batch"));
        }
    }
    // The premise, by the counts: no frozen table stood when the batch was
    // written, so its commit froze at most one; only the writer hands a
    // seal, so what is in flight once the commit returned is the batch's
    // or nothing; and a seal of the batch waits at the hold, having
    // written nothing, before the arm. One that lands without having been
    // counted there passed the hold.
    for (name, d) in [("z", &*z), ("r", &*r)] {
        let sealing = d.in_flight().0;
        let seen = std::cell::Cell::new((0, 0, sealing));
        common::wait_for_with(
            || {
                let now = (
                    d.seals_at_landing_hold(),
                    d.frozen_tables(),
                    d.in_flight().0,
                );
                seen.set(now);
                now.0 > 1 || now.1 > 1 || now.0 == usize::from(sealing) || !now.2
            },
            || {
                format!(
                    "{name}: the seal of a seal step's batch at the hold, by its counts {seen:?}"
                )
            },
        );
        let (held, frozen, _) = seen.get();
        let why = if held > 1 || frozen > 1 {
            format!("left {held} seals at the hold and {frozen} frozen tables")
        } else if held != usize::from(sealing) {
            "landed past the hold".into()
        } else {
            continue;
        };
        let_go(z, r)?;
        return Err(format!("{name}: the seal of a seal step's batch {why}"));
    }
    for d in [&*z, &*r] {
        match kind {
            0 => d.fail_next_seal_sync(),
            1 => d.fail_next_seal_dir_sync(),
            2 => d.fail_next_landing(),
            _ => d.fail_next_slot_sync(),
        }
    }
    let_go(z, r)?;
    let mut reached = [false; 2];
    for (i, d) in [&mut *z, &mut *r].into_iter().enumerate() {
        let name = ["z", "r"][i];
        // The calls that bring the segment work to the step, an inline
        // upkeep's included, in turn, each with what its row says it
        // answers once the failure was: `None` where any answer will do.
        let mut answers: Vec<(&str, Option<Answer>, supdb::Result<()>)> = Vec::new();
        if row.by_seal {
            answers.push(("a seal", None, d.seal()));
        }
        answers.push(("a commit", Some(row.commit_after), d.commit()));
        answers.push(("a flush", Some(row.flush_after), d.flush()));
        answers.push(("a settle", Some(row.settle_after), d.settle()));
        answers.push(("the flush after", Some(row.flush_after), d.flush()));
        answers.push(("the commit after", Some(row.commit_after), d.commit()));
        answers.push(("the commit after that", Some(row.commit_after), d.commit()));
        let said = |a: &supdb::Result<()>| matches!(a, Err(e) if e.to_string().contains(&words));
        let shown = |answers: &[(&str, Option<Answer>, supdb::Result<()>)]| {
            answers
                .iter()
                .map(|(w, _, a)| format!("{w}: {a:?}"))
                .collect::<Vec<_>>()
                .join("; ")
        };
        match answers.iter().position(|(_, _, a)| said(a)) {
            // Not come to: whose calls here wrote no slot, or brought no
            // seal to the step.
            None if answers.iter().all(|(_, _, a)| a.is_ok()) => {}
            None => {
                return Err(format!(
                    "{name}: a failed {} answered as another failure: {}",
                    row.step,
                    shown(&answers)
                ))
            }
            Some(f) => {
                if answers[..f].iter().any(|(_, _, a)| a.is_err()) {
                    return Err(format!(
                        "{name}: a call failed ahead of the failed {}'s answer: {}",
                        row.step,
                        shown(&answers)
                    ));
                }
                // Whether the failure posted for the writer was taken: by a
                // commit that answered it, or by a call that answered the
                // error itself rather than the stop.
                let took = |w: &str, a: &supdb::Result<()>| matches!(a, Err(e) if (w.contains("commit") && said(a)) || e.to_string() == words);
                let mut taken = took(answers[f].0, &answers[f].2);
                for (w, want, a) in &answers[f + 1..] {
                    let mut want = *want;
                    if w.contains("commit") && !taken {
                        want = Some(row.first_commit);
                    }
                    taken |= took(w, a);
                    let got = if said(a) {
                        Answer::It
                    } else if a.is_ok() {
                        Answer::Ok
                    } else {
                        return Err(format!(
                            "{name}: {w} after a failed {} answered another failure: {}",
                            row.step,
                            shown(&answers)
                        ));
                    };
                    if want.is_some_and(|w| w != got && w != Answer::Either) {
                        return Err(format!(
                            "{name}: {w} after a failed {} answered {got:?}, where SEAL_STEPS says {want:?}: {}",
                            row.step,
                            shown(&answers)
                        ));
                    }
                }
                reached[i] = true;
            }
        }
        let sync = d.sync();
        let got = if said(&sync) {
            Answer::It
        } else if sync.is_ok() {
            Answer::Ok
        } else {
            return Err(format!(
                "{name}: a sync after a failed {}: {sync:?}",
                row.step
            ));
        };
        // One that never came to the step answers its sync as any store.
        let want = match (reached[i], frames) {
            (false, _) => Answer::Ok,
            (true, true) => row.sync_after,
            (true, false) => row.sync_after_frameless,
        };
        if got != want {
            return Err(format!(
                "{name}: a sync after a failed {} answered {got:?}, where SEAL_STEPS says {want:?}",
                row.step
            ));
        }
        d.watch_slot_writes(None);
    }
    // With no frames, a store whose seal's step failed holds the flush's
    // point after its reopen; both stores came to the step, or neither.
    if !frames && row.by_seal && reached.contains(&true) {
        if reached != [true, true] {
            return Err(format!(
                "a failed {} came to one store of the two in a seed with no frames: {reached:?}",
                row.step
            ));
        }
        *model = durable.clone();
        power_back(model);
    }
    // With no frames, a store whose slot's fdatasync failed holds the
    // batch only where the slot that failed covers it.
    let mut back = [false; 2];
    if !frames && !row.by_seal {
        for i in 0..2 {
            if !reached[i] {
                continue;
            }
            let w = *last[i].lock().unwrap_or_else(|e| e.into_inner());
            back[i] = match w {
                Some(w) if w.covered >= after[i] => false,
                Some(w) if w.covered <= before[i] => true,
                None => true,
                Some(w) => {
                    return Err(format!(
                        "{}: the slot whose fdatasync failed covers {} of the batch's {}..{}",
                        ["z", "r"][i],
                        w.covered,
                        before[i],
                        after[i]
                    ))
                }
            };
        }
    }
    Ok(SealStep {
        kind,
        reached,
        back,
        durable,
        batch,
    })
}

fn commit_both(
    z: &mut Db,
    r: &mut Db,
    model: &mut Model,
    staged: &mut Vec<Op>,
) -> Result<(), String> {
    z.commit().map_err(|e| format!("commit z: {e}"))?;
    r.commit().map_err(|e| format!("commit r: {e}"))?;
    let empty = staged.is_empty();
    land(model, staged);
    power_commit(model, empty);
    note_commit("commit", z, r);
    Ok(())
}

fn op_key(op: &Op) -> &[u8] {
    match op {
        Op::Append(k, _) | Op::Delete(k) | Op::Put(k, _) => k,
    }
}

fn op_value(op: &Op) -> Option<&[u8]> {
    match op {
        Op::Append(_, v) | Op::Put(_, v) => Some(v),
        Op::Delete(_) => None,
    }
}

/// A value in hex with its length, cut to its first 32 bytes past 48.
fn hexv(v: &[u8]) -> String {
    if v.len() <= 48 {
        format!("{}({})", show(v), v.len())
    } else {
        format!("{}..({})", show(&v[..32]), v.len())
    }
}

fn hexvs(vs: &[Vec<u8>]) -> String {
    let all: Vec<String> = vs.iter().map(|v| hexv(v)).collect();
    format!("[{}]", all.join(", "))
}

fn op_line(op: &Op) -> String {
    match op {
        Op::Append(_, v) => format!("Append {}", hexv(v)),
        Op::Put(_, v) => format!("Put {}", hexv(v)),
        Op::Delete(_) => "Delete".into(),
    }
}

/// For each entry, the `Commit` or `Lost` that ended it where it is a
/// write; `None` for a write still staged at the record's end.
fn fates(recs: &[Rec]) -> Vec<Option<usize>> {
    let mut out = vec![None; recs.len()];
    let mut pending = Vec::new();
    for (i, rec) in recs.iter().enumerate() {
        match rec {
            Rec::Write { .. } => pending.push(i),
            Rec::Commit { .. } | Rec::Lost { .. } | Rec::Dropped { .. } => {
                for w in pending.drain(..) {
                    out[w] = Some(i);
                }
            }
            Rec::Event { .. } => {}
        }
    }
    out
}

fn fate_line(recs: &[Rec], end: Option<usize>) -> String {
    match end.map(|j| &recs[j]) {
        Some(Rec::Commit { step, how, .. }) if *how == "close" => {
            format!("committed by the close at s{step}")
        }
        Some(Rec::Commit { step, .. }) => format!("committed at s{step}"),
        Some(Rec::Lost { step }) => format!("dropped by the crash at s{step}"),
        Some(Rec::Dropped { step, how }) => format!("dropped by the {how} at s{step}"),
        _ => "staged at the record's end".into(),
    }
}

/// Both stores' counts where they moved since `prev`, or whole where
/// there is nothing to move from: a reopen's stores count from zero.
fn counts_line(prev: Option<&Counts>, now: &Counts) -> String {
    let mut parts = Vec::new();
    for (s, name) in ["z", "r"].iter().enumerate() {
        let mut moved = Vec::new();
        for (c, n) in COUNT_NAMES.iter().enumerate() {
            let v = now[s][c] as i64;
            match prev {
                Some(p) if v != p[s][c] as i64 => {
                    moved.push(format!("{n}{:+}", v - p[s][c] as i64));
                }
                None if v != 0 => moved.push(format!("{n} {v}")),
                _ => {}
            }
        }
        if !moved.is_empty() {
            parts.push(format!("{name} {}", moved.join(" ")));
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" [{}]", parts.join("; "))
    }
}

/// The key's history from the seed's record, one line an entry that
/// touches it: each write with its step and its fate, each commit that
/// took one with the model's value after it, each crash that dropped one,
/// and every check with the model's value there and both stores' counts
/// whole. The entries between are one line each gap -- the seals, flushes,
/// settles, bursts, closes, crashes and reopens, and the commits where the
/// counts moved -- each with the counts that moved since the entry before.
fn history_of(recs: &[Rec], key: &[u8]) -> String {
    let ends = fates(recs);
    let mut lines: Vec<String> = Vec::new();
    let mut between: Vec<String> = Vec::new();
    // The model's value of the key, replayed by the model's own `apply`.
    let mut model: Model = BTreeMap::new();
    let mut staged: Vec<&Op> = Vec::new();
    let mut prev: Option<&Counts> = None;
    let mut writes = 0usize;
    let value = |m: &Model| hexvs(m.get(key).map_or(&[][..], |v| v.as_slice()));
    let gap = |between: &mut Vec<String>, lines: &mut Vec<String>| {
        if !between.is_empty() {
            lines.push(format!("    .. {}", between.join(", ")));
            between.clear();
        }
    };
    for (i, rec) in recs.iter().enumerate() {
        match rec {
            Rec::Write { step, op } => {
                if op_key(op) == key {
                    gap(&mut between, &mut lines);
                    writes += 1;
                    lines.push(format!(
                        "  s{step} {} -- {}",
                        op_line(op),
                        fate_line(recs, ends[i])
                    ));
                    staged.push(op);
                }
            }
            Rec::Commit { step, how, counts } => {
                let moved = counts_line(prev, counts);
                prev = Some(counts);
                if staged.is_empty() {
                    if !moved.is_empty() || *how != "commit" {
                        between.push(format!("s{step} {how}{moved}"));
                    }
                } else {
                    for op in staged.drain(..) {
                        apply(&mut model, op);
                    }
                    gap(&mut between, &mut lines);
                    lines.push(format!(
                        "  s{step} {how}{moved}: the model's value {}",
                        value(&model)
                    ));
                }
            }
            Rec::Lost { step } => {
                if !staged.is_empty() {
                    gap(&mut between, &mut lines);
                    lines.push(format!(
                        "  s{step} crash: {} staged write(s) of the key dropped",
                        staged.len()
                    ));
                    staged.clear();
                }
            }
            Rec::Dropped { step, how } => {
                if !staged.is_empty() {
                    gap(&mut between, &mut lines);
                    lines.push(format!(
                        "  s{step} {how}: {} staged write(s) of the key dropped",
                        staged.len()
                    ));
                    staged.clear();
                }
            }
            Rec::Event { step, what, counts } => {
                let whole = what.starts_with("reopen");
                let moved = counts_line(if whole { None } else { prev }, counts);
                prev = Some(counts);
                if what.starts_with("check") {
                    gap(&mut between, &mut lines);
                    lines.push(format!(
                        "  s{step} {what}: the model's value {}; counts{}",
                        value(&model),
                        counts_line(None, counts)
                    ));
                } else {
                    between.push(format!("s{step} {what}{moved}"));
                }
            }
        }
    }
    gap(&mut between, &mut lines);
    format!(
        "key {} (len {}): {writes} write(s), the model's value at the record's end {}\n{}",
        show(key),
        key.len(),
        value(&model),
        lines.join("\n")
    )
}

fn history(key: &[u8]) -> String {
    LOG.with_borrow(|l| history_of(&l.recs, key))
}

/// The writes of the seed's record that wrote `v`: the key's own, then
/// other keys', a few of each, newest first.
fn provenance(key: &[u8], v: &[u8]) -> String {
    LOG.with_borrow(|l| {
        let ends = fates(&l.recs);
        let (mut own, mut other) = (Vec::new(), Vec::new());
        for (i, rec) in l.recs.iter().enumerate().rev() {
            let Rec::Write { step, op } = rec else {
                continue;
            };
            if op_value(op) != Some(v) {
                continue;
            }
            let kind = match op {
                Op::Append(..) => "Append",
                Op::Put(..) => "Put",
                Op::Delete(..) => unreachable!("a delete writes no value"),
            };
            let what = format!("{kind} at s{step}, {}", fate_line(&l.recs, ends[i]));
            if op_key(op) == key {
                own.push(format!("the key's own {what}"));
            } else {
                other.push(format!("key {}'s {what}", show(op_key(op))));
            }
        }
        if own.is_empty() && other.is_empty() {
            return "no write of the seed's".into();
        }
        let (n_own, n_other) = (own.len(), other.len());
        own.truncate(4);
        other.truncate(4);
        let mut out = own;
        out.extend(other);
        format!(
            "{} ({n_own} of the key's own, {n_other} of other keys')",
            out.join("; ")
        )
    })
}

/// A key a check found wrong, said in full on stderr, since a failure's
/// line is cut short: what was read and what the model wants, in hex; the
/// earlier write each value read and not wanted equals; the reader's
/// sources for the key; and, the first time a seed's check finds the key
/// wrong, its history. `got` is `None` where the check read no values.
fn explain(label: &str, src: &Reader, key: &[u8], got: Option<&[Vec<u8>]>, want: &[Vec<u8>]) {
    let step = STEP.get();
    eprintln!(
        "DETAIL {label} [step {step}] key {} (len {}): got {}, want {}",
        show(key),
        key.len(),
        got.map_or_else(|| "-".to_string(), hexvs),
        hexvs(want)
    );
    for (i, v) in got.unwrap_or_default().iter().enumerate() {
        if !want.contains(v) {
            eprintln!(
                "DETAIL {label} [step {step}] got value {i} {} is {}",
                hexv(v),
                provenance(key, v)
            );
        }
    }
    eprintln!(
        "SOURCES {label} [step {step}] key {}: {}",
        show(key),
        src.debug_key(key)
    );
    if LOG.with_borrow_mut(|l| l.shown.insert(key.to_vec())) {
        eprintln!("HISTORY [step {step}] {}", history(key));
    }
}

/// The record's writes and events hashed (FNV-1a), the counts left out:
/// a function of the draws alone.
fn log_hash() -> (usize, u64) {
    LOG.with_borrow(|l| {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        let mut eat = |b: &[u8]| {
            for &x in b {
                h = (h ^ x as u64).wrapping_mul(0x0100_0000_01b3);
            }
            // A separator no length ambiguity crosses.
            h = (h ^ 0x1ff).wrapping_mul(0x0100_0000_01b3);
        };
        for rec in &l.recs {
            match rec {
                Rec::Write { step, op } => {
                    let kind: &[u8] = match op {
                        Op::Append(..) => b"A",
                        Op::Put(..) => b"P",
                        Op::Delete(..) => b"D",
                    };
                    eat(kind);
                    eat(&step.to_le_bytes());
                    eat(op_key(op));
                    eat(op_value(op).unwrap_or_default());
                }
                Rec::Commit { step, how, .. } => {
                    eat(how.as_bytes());
                    eat(&step.to_le_bytes());
                }
                Rec::Lost { step } => {
                    eat(b"lost");
                    eat(&step.to_le_bytes());
                }
                Rec::Dropped { step, how } => {
                    eat(how.as_bytes());
                    eat(&step.to_le_bytes());
                }
                Rec::Event { step, what, .. } => {
                    eat(what.as_bytes());
                    eat(&step.to_le_bytes());
                }
            }
        }
        (l.recs.len(), h)
    })
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn read_vec(r: &Reader, key: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let mut v = Vec::new();
    let n = r
        .read_all(key, |x| v.push(x.to_vec()))
        .map_err(|e| format!("read error {e}"))?;
    if n as usize != v.len() {
        return Err(format!("read_all returned {n} but emitted {}", v.len()));
    }
    Ok(v)
}

/// The elements of the sorted `a` that the sorted `b` does not match, as multisets.
fn minus<'a>(a: &[&'a [u8]], b: &[&[u8]]) -> Vec<&'a [u8]> {
    let (mut out, mut j) = (Vec::new(), 0);
    for x in a {
        while j < b.len() && b[j] < *x {
            j += 1;
        }
        if j < b.len() && b[j] == *x {
            j += 1;
        } else {
            out.push(*x);
        }
    }
    out
}

/// What kind of wrong an answer is, so that failures sort by what failed and
/// not by which key or how many values.
fn shape(got: &[Vec<u8>], want: &[Vec<u8>]) -> String {
    if want.is_empty() {
        return "a deleted or absent key listed".into();
    }
    if got.is_empty() {
        return "a present key read as empty".into();
    }
    let first = got.iter().zip(want).position(|(g, w)| g != w);
    let mut g: Vec<&[u8]> = got.iter().map(|v| v.as_slice()).collect();
    let mut w: Vec<&[u8]> = want.iter().map(|v| v.as_slice()).collect();
    g.sort_unstable();
    w.sort_unstable();
    let (extra, missing) = (minus(&g, &w), minus(&w, &g));
    let kind = if extra.is_empty() && missing.is_empty() {
        "values out of order".to_string()
    } else if missing.is_empty() {
        if extra.iter().all(|x| w.binary_search(x).is_ok()) {
            format!("{} value(s) duplicated", extra.len())
        } else {
            format!("{} value(s) not in the model's list", extra.len())
        }
    } else if extra.is_empty() {
        format!("{} value(s) missing", missing.len())
    } else {
        format!(
            "{} value(s) missing and {} not in the model's list",
            missing.len(),
            extra.len()
        )
    };
    match first {
        Some(i) => format!("{kind}, first difference at {i}"),
        None => format!("{kind}, one a prefix of the other"),
    }
}

/// Record a failed check, and say so at once: a seed that goes on to hang,
/// abort or fail a call has still named the first wrong answer it was given.
fn fail(fails: &mut Vec<String>, msg: String) {
    let shown: String = msg.chars().take(600).collect();
    eprintln!("CHECK FAILED [step {}]: {shown}", STEP.get());
    fails.push(msg);
}

/// Keys a check explains in full (`explain`) before it only counts them.
const EXPLAINED: usize = 3;

fn check_keys(label: &str, r: &Reader, model: &Model, keys: &[Vec<u8>], fails: &mut Vec<String>) {
    let mut explained = 0;
    for k in keys {
        let want = model.get(k).cloned().unwrap_or_default();
        let before = fails.len();
        let got = match read_vec(r, k) {
            Ok(got) if got == want => Some(got),
            Ok(got) => {
                fail(fails, format!(
                    "{label}: read of key {} (len {}): {}: got {} values {:?}.., want {} values {:?}..",
                    show(k),
                    k.len(),
                    shape(&got, &want),
                    got.len(),
                    got.iter().take(3).map(|v| v.len()).collect::<Vec<_>>(),
                    want.len(),
                    want.iter().take(3).map(|v| v.len()).collect::<Vec<_>>(),
                ));
                Some(got)
            }
            Err(e) => {
                fail(fails, format!("{label}: read of key {}: {e}", show(k)));
                None
            }
        };
        match r.count(k) {
            Ok(n) if n as usize == want.len() => {}
            Ok(n) => fail(
                fails,
                format!(
                    "{label}: count of key {} (len {}): got {n}, want {}",
                    show(k),
                    k.len(),
                    want.len()
                ),
            ),
            Err(e) => fail(fails, format!("{label}: count of key {}: {e}", show(k))),
        }
        if fails.len() > before && explained < EXPLAINED {
            explained += 1;
            explain(label, r, k, got.as_deref(), &want);
        }
        if fails.len() > 20 {
            return;
        }
    }
}

/// A raw scan of the whole store, as the model it answers and the faults of
/// its order: keys ascending, each key's values together.
fn scan_all(r: &Reader) -> (Model, Vec<String>) {
    let mut m: Model = BTreeMap::new();
    let mut faults = Vec::new();
    let mut last: Option<Vec<u8>> = None;
    r.scan(b"", usize::MAX, |k, v| {
        match &last {
            Some(l) if l.as_slice() == k => {}
            Some(l) if l.as_slice() > k => faults.push(format!(
                "scan emitted key {} after key {}",
                show(k),
                show(l)
            )),
            _ => {
                if m.contains_key(k) {
                    faults.push(format!(
                        "scan emitted key {} again after other keys",
                        show(k)
                    ));
                }
            }
        }
        last = Some(k.to_vec());
        m.entry(k.to_vec()).or_default().push(v.to_vec())
    })
    .unwrap();
    faults.truncate(3);
    (m, faults)
}

/// The whole store a page at a time (`Reader::scan_page`), `page` keys a
/// page, as the model the pages answer together and the faults of their
/// counts and order: every page hands over `page` keys, each holding a
/// value, and names where the next starts, but the last, which hands over
/// fewer and names none.
fn page_all(r: &Reader, page: usize) -> (Model, Vec<String>) {
    let mut m: Model = BTreeMap::new();
    let mut faults = Vec::new();
    let mut from: Vec<u8> = Vec::new();
    let mut last: Option<Vec<u8>> = None;
    for turn in 0usize.. {
        let mut keys = 0usize;
        let p = r
            .scan_page(
                &from,
                page,
                common::kv(&mut |k, v| {
                    if last.as_deref() != Some(k) {
                        if last.as_deref().is_some_and(|l| l > k) || m.contains_key(k) {
                            faults.push(format!(
                                "page {turn} of {page} handed over key {} out of order",
                                show(k)
                            ));
                        }
                        keys += 1;
                        last = Some(k.to_vec());
                    }
                    m.entry(k.to_vec()).or_default().push(v.to_vec())
                }),
            )
            .unwrap();
        if p.keys != keys {
            faults.push(format!(
                "page {turn} of {page} from {} counted {} keys and handed over {keys}",
                show(&from),
                p.keys
            ));
        }
        match p.next {
            Some(next) if keys == page && next > from => from = next,
            Some(next) => {
                faults.push(format!(
                    "page {turn} of {page} from {} handed over {keys} keys and named the next at {}",
                    show(&from),
                    show(&next)
                ));
                break;
            }
            None => {
                if keys >= page {
                    faults.push(format!(
                        "page {turn} of {page} from {} handed over a full page and named no next",
                        show(&from)
                    ));
                }
                break;
            }
        }
        if faults.len() >= 3 {
            break;
        }
    }
    faults.truncate(3);
    (m, faults)
}

/// The keys some scans of a source begin and end at, drawn from `keys`, the
/// absent ones among them, and the pages' size.
struct Ends<'a> {
    page: usize,
    keys: &'a [Vec<u8>],
    rng: &'a mut Rng,
}

/// `src`, named `name`, walked a page at a time and by scans with a start,
/// an end, a prefix and a limit, each drawn (`Ends`), and whole with other calls
/// made inside it, against `want`, the live keys it is to answer.
fn paged_against(name: &str, src: &Reader, want: &Model, ends: &mut Ends, fails: &mut Vec<String>) {
    let page = ends.page;
    let (got, faults) = page_all(src, page);
    for x in faults {
        fail(fails, format!("{name} paged by {page}: {x}"));
    }
    if got != *want {
        explain_scan(&format!("{name} pages of {page}"), src, &got, want);
        fail(
            fails,
            format!(
                "{name} paged by {page} differs from the model: {}",
                model_diff(&got, want)
            ),
        );
    }
    for _ in 0..2 {
        let mut key = || ends.keys[ends.rng.below(ends.keys.len())].clone();
        let (from, to, mut prefix) = (key(), key(), key());
        prefix.truncate(ends.rng.below(prefix.len() + 1));
        let limit = [usize::MAX, 1 + ends.rng.below(20)][ends.rng.below(2)];
        for what in ["a start", "a range", "a prefix"] {
            let within = |k: &[u8]| match what {
                "a start" => k >= &from[..],
                "a range" => k >= &from[..] && k < &to[..],
                _ => k.starts_with(&prefix),
            };
            let mut got = Model::new();
            let f = &mut |k: &[u8], v: &[u8]| {
                got.entry(k.to_vec()).or_default().push(v.to_vec());
            };
            let n = match what {
                "a start" => src.scan(&from, limit, common::kv(f)),
                "a range" => src.scan_range(&from, &to, limit, common::kv(f)),
                _ => src.scan_prefix(&prefix, limit, common::kv(f)),
            }
            .unwrap();
            let want: Model = want
                .iter()
                .filter(|(k, _)| within(k))
                .take(limit)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if got != want || n != want.len() {
                fail(
                    fails,
                    format!(
                        "{name}: a scan by {what}, from {} to {} under {} for {limit} keys, counted {n}: {}",
                        show(&from),
                        show(&to),
                        show(&prefix),
                        model_diff(&got, &want)
                    ),
                );
            }
        }
    }
    // And walked with other calls of the same handle made inside its
    // callback, each drawn (`nested`), and the walk's own answer unmoved.
    let every = 5 + ends.rng.below(60);
    let (mut at, mut wrong) = (0, None);
    let mut walked: Model = BTreeMap::new();
    let (keys, rng) = (ends.keys, &mut ends.rng);
    let mut walk = |k: &[u8], v: &[u8]| {
        walked.entry(k.to_vec()).or_default().push(v.to_vec());
        at += 1;
        if at % every == 0 && wrong.is_none() && !keys.is_empty() {
            wrong = nested(src, want, &keys[rng.below(keys.len())], rng);
        }
    };
    src.scan(b"", usize::MAX, common::kv(&mut walk)).unwrap();
    if let Some(w) = wrong {
        fail(
            fails,
            format!("{name}: {w}, made inside a scan's callback, differs from the model"),
        );
    }
    if walked != *want {
        fail(
            fails,
            format!(
                "{name}: a scan with reads made in its callback differs from the model: {}",
                model_diff(&walked, want)
            ),
        );
    }
}

/// One call of a handle, drawn, made while a scan of it hands over a value:
/// a point read, a count, a short scan, a page, a cursor or a scan of the
/// whole store, from `key`, each of the state the scan is of, `want`; or a
/// snapshot taken, or let go, about a point read. What differed.
fn nested(src: &Reader, want: &Model, key: &[u8], rng: &mut Rng) -> Option<String> {
    let read = || {
        let mut got = Vec::new();
        src.read_all(key, common::vf(&mut |v| got.push(v.to_vec())))
            .unwrap();
        got == want.get(key).cloned().unwrap_or_default()
    };
    let scanned = |from: &[u8], limit: usize, paged: bool| {
        let mut got: Model = BTreeMap::new();
        let f = &mut |k: &[u8], v: &[u8]| {
            got.entry(k.to_vec()).or_default().push(v.to_vec());
        };
        if paged {
            src.scan_page(from, limit, common::kv(f)).unwrap();
        } else {
            src.scan(from, limit, common::kv(f)).unwrap();
        }
        got.iter().eq(want.range(from.to_vec()..).take(limit))
    };
    let (what, same) = match rng.below(16) {
        0..=5 => ("a point read of", read()),
        6 => {
            let n = want.get(key).map_or(0, |v| v.len() as u64);
            ("a count of", src.count(key).unwrap() == n)
        }
        7..=10 => ("a scan of three from", scanned(key, 3, false)),
        11 => ("a page of two from", scanned(key, 2, true)),
        12 | 13 => {
            let mut c = src.cursor(key, 3);
            let mut got: Model = BTreeMap::new();
            while let Some((k, v)) = c.next_value().unwrap() {
                got.entry(k.to_vec()).or_default().push(v.to_vec());
            }
            let from = want.range(key.to_vec()..).take(3);
            ("a cursor over three from", got.iter().eq(from))
        }
        14 => (
            "a scan of the whole store beside",
            scanned(b"", usize::MAX, false),
        ),
        _ => {
            // The writer's own handle takes none, and one that holds a
            // snapshot has it held: `want` is what it holds.
            let held = src.isolation() == supdb::Isolation::Snapshot;
            src.snapshot();
            let under = read();
            if !held {
                src.release();
            }
            ("a snapshot about a read of", under && read())
        }
    };
    (!same).then(|| format!("{what} {}", show(key)))
}

/// A claimed handle, a snapshot or a checkpoint, named `name`, scanned
/// whole, a page at a time and by drawn ends against `want`.
fn scanned_against(
    name: &str,
    src: &Reader,
    want: &Model,
    ends: &mut Ends,
    fails: &mut Vec<String>,
) {
    let want = live(want);
    let (got, faults) = scan_all(src);
    for x in faults {
        fail(fails, format!("{name}: {x}"));
    }
    if got != want {
        explain_scan(&format!("{name} scan"), src, &got, &want);
        fail(
            fails,
            format!(
                "{name}: a scan differs from the model: {}",
                model_diff(&got, &want)
            ),
        );
    }
    paged_against(name, src, &want, ends, fails);
}

/// The paged walk of `paged_against` beside the model, for `src` named
/// `name`, and where the
/// model's deleted keys still stand -- `seen` counted for each place -- a
/// partition holding one with nothing above it a fault, since no partition
/// holds a record with no value and a delete above one is the only thing
/// that would take its values away.
fn paged_check(
    name: &str,
    src: &Reader,
    model: &Model,
    ends: &mut Ends,
    seen: &mut [u64; 4],
    fails: &mut Vec<String>,
) {
    paged_against(name, src, &live(model), ends, fails);
    let mut met = [false; 3];
    for (k, _) in model.iter().filter(|(_, v)| v.is_empty()) {
        let [unsealed, piece, part] = src.holders_of(k);
        met[0] |= unsealed;
        met[1] |= piece;
        met[2] |= part && (unsealed || piece);
        if part && !unsealed && !piece {
            fail(
                fails,
                format!(
                    "{name}: a partition holds deleted key {} with nothing above it",
                    show(k)
                ),
            );
        }
    }
    seen[0] += 1;
    for (n, m) in seen[1..].iter_mut().zip(met) {
        *n += u64::from(m);
    }
}

fn live(model: &Model) -> Model {
    model
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn absent_around(keys: &[Vec<u8>], rng: &mut Rng) -> Vec<Vec<u8>> {
    let mut v = Vec::new();
    for k in keys {
        if rng.chance(30) {
            let mut a = k.clone();
            a.push(0);
            v.push(a);
            let mut b = k.clone();
            b.push(0xff);
            v.push(b);
            if let Some((&last, head)) = k.split_last() {
                v.push(head.to_vec());
                let mut c = head.to_vec();
                c.push(last.wrapping_add(1));
                v.push(c);
                let mut d = head.to_vec();
                d.push(last.wrapping_sub(1));
                v.push(d);
            }
        }
    }
    v.push(Vec::new());
    v.push(vec![0]);
    v.push(vec![0xff; 8]);
    v.push(b"zzzzzzzz".to_vec());
    v
}

/// The first key, in key order, that `got` answers differently from the
/// model: one the model has and `got` answers otherwise or not at all, or
/// one `got` lists that the model does not.
fn first_diff_key(got: &Model, want: &Model) -> Option<Vec<u8>> {
    let differs = want
        .iter()
        .find(|(k, w)| got.get(*k) != Some(w))
        .map(|(k, _)| k);
    let extra = got.keys().find(|k| !want.contains_key(*k));
    match (differs, extra) {
        (Some(a), Some(b)) => Some(a.min(b).clone()),
        (a, b) => a.or(b).cloned(),
    }
}

/// The first key a whole scan answered wrongly, said in full (`explain`).
fn explain_scan(label: &str, src: &Reader, got: &Model, want: &Model) {
    if let Some(k) = first_diff_key(got, want) {
        let none = Vec::new();
        explain(
            label,
            src,
            &k,
            Some(got.get(&k).unwrap_or(&none)),
            want.get(&k).unwrap_or(&none),
        );
    }
}

fn model_diff(got: &Model, want: &Model) -> String {
    let mut out = Vec::new();
    for (k, w) in want {
        match got.get(k) {
            None => out.push(format!(
                "present key {} missing ({} values)",
                show(k),
                w.len()
            )),
            Some(g) if g != w => out.push(format!(
                "key {}: {}: got {} values (lens {:?}), want {} (lens {:?})",
                show(k),
                shape(g, w),
                g.len(),
                g.iter().take(4).map(|v| v.len()).collect::<Vec<_>>(),
                w.len(),
                w.iter().take(4).map(|v| v.len()).collect::<Vec<_>>()
            )),
            _ => {}
        }
        if out.len() >= 3 {
            break;
        }
    }
    for k in got.keys() {
        if !want.contains_key(k) {
            out.push(format!(
                "deleted or absent key {} listed ({} values)",
                show(k),
                got[k].len()
            ));
            if out.len() >= 5 {
                break;
            }
        }
    }
    format!(
        "{} keys got, {} want; {}",
        got.len(),
        want.len(),
        out.join("; ")
    )
}

struct Handle {
    r: Reader,
    snap: Option<Model>,
}

/// A cursor held open across steps, with the handle it reads through and
/// what is left of the state it was made at.
struct Held {
    /// Borrows `*r`: gone before it is (`Drop`).
    c: Option<supdb::Cursor<'static>>,
    r: *mut Reader,
    rest: std::collections::VecDeque<(Vec<u8>, Vec<u8>)>,
    made: u64,
    /// The commits made while it stands.
    crossed: u64,
}

impl Held {
    fn new(h: Reader, from: &[u8], limit: usize, model: &Model) -> Held {
        let r = Box::into_raw(Box::new(h));
        // SAFETY: `r` is a live box, freed in `drop` alone, once the cursor
        // that borrows it is gone.
        let c = unsafe { &*r }.cursor(from, limit);
        let rest = model
            .iter()
            .filter(|(k, v)| k.as_slice() >= from && !v.is_empty())
            .take(limit)
            .flat_map(|(k, v)| v.iter().map(|v| (k.clone(), v.clone())))
            .collect();
        Held {
            c: Some(c),
            r,
            rest,
            made: STEP.get() as u64,
            crossed: 0,
        }
    }

    /// The next `n` values held to the state; whether any is left.
    fn read(&mut self, n: usize, fails: &mut Vec<String>) -> Result<bool, String> {
        let c = self.c.as_mut().expect("a cursor until the drop");
        for _ in 0..n {
            let got = c.next_value().map_err(|e| format!("a cursor held: {e}"))?;
            let want = self.rest.pop_front();
            if got != want.as_ref().map(|(k, v)| (&k[..], &v[..])) {
                let said = |x: Option<(&[u8], &[u8])>| {
                    x.map_or("its end".into(), |(k, v)| {
                        format!("{}: {}", show(k), hexv(v))
                    })
                };
                let line = format!(
                    "a cursor made at step {} answered {}, where the state it was made at has {}",
                    self.made,
                    said(got),
                    said(want.as_ref().map(|(k, v)| (&k[..], &v[..])))
                );
                fail(fails, line);
                return Ok(false);
            }
            if want.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        drop(self.c.take());
        // SAFETY: made by `Box::into_raw` in `new` and freed here alone; the
        // cursor that borrowed it is dropped above.
        drop(unsafe { Box::from_raw(self.r) });
    }
}

/// What a seed holds and does beside its steps, by a generator of its own:
/// a cursor on `z` held open across them, and a handle on `z` that reads
/// the staged batch. A transaction and a checkpoint take their draws here
/// too.
struct Beside {
    rng: Rng,
    cursor: Option<Held>,
    dirty: Option<Reader>,
}

/// A transaction of appends, deletes, puts and reads on both stores, each
/// read through it held to the model with what is staged and its own
/// writes over it; committed with the staged batch, or aborted, which
/// leaves the batch staged as it was. Whether it was committed.
fn txn_body(
    rng: &mut Rng,
    pool: &[Vec<u8>],
    (z, r): (&mut Db, &mut Db),
    model: &mut Model,
    staged: &mut Vec<Op>,
    fails: &mut Vec<String>,
) -> Result<bool, String> {
    let mut view = model.clone();
    for op in staged.iter() {
        apply(&mut view, op);
    }
    let few: Vec<Vec<u8>> = (0..3)
        .map(|_| pool[rng.below(pool.len())].clone())
        .collect();
    power_beside_shared(z, r);
    let (mut tz, mut tr) = (z.begin(), r.begin());
    let mut own = Vec::new();
    for i in 0..1 + rng.below(10) {
        let k = few[rng.below(few.len())].clone();
        let v = format!("t{}-{i}", STEP.get()).into_bytes();
        let ops = match rng.below(6) {
            0..=2 => vec![Op::Append(k, v)],
            3 => vec![Op::Delete(k)],
            4 => vec![Op::Delete(k.clone()), Op::Append(k, v)],
            _ => Vec::new(),
        };
        for op in ops {
            for t in [&mut tz, &mut tr] {
                match &op {
                    Op::Append(k, v) => t.append(k, v),
                    Op::Delete(k) => t.delete(k),
                    Op::Put(..) => unreachable!("a transaction appends and deletes"),
                }
            }
            apply(&mut view, &op);
            own.push(op);
        }
        if rng.chance(40) {
            let k = &few[rng.below(few.len())];
            let want = view.get(k).cloned().unwrap_or_default();
            for (name, t) in [("z", &tz), ("r", &tr)] {
                let mut got = Vec::new();
                let n = t
                    .read_all(k, common::vf(&mut |v: &[u8]| got.push(v.to_vec())))
                    .map_err(|e| format!("a read in {name}'s transaction: {e}"))?;
                let c = t
                    .count(k)
                    .map_err(|e| format!("a count in {name}'s transaction: {e}"))?;
                if got != want || n != want.len() as u64 || c != n {
                    fail(
                        fails,
                        format!(
                            "{name}'s transaction reads key {}: {}: {n} values, {c} counted, the model {}",
                            show(k),
                            shape(&got, &want),
                            want.len()
                        ),
                    );
                }
            }
        }
    }
    if rng.chance(30) {
        tz.abort();
        tr.abort();
        return Ok(false);
    }
    tz.commit()
        .map_err(|e| format!("commit z's transaction: {e}"))?;
    tr.commit()
        .map_err(|e| format!("commit r's transaction: {e}"))?;
    for op in own {
        note(Rec::Write {
            step: STEP.get(),
            op: op.clone(),
        });
        staged.push(op);
    }
    land(model, staged);
    power_mark(model);
    note_commit("transaction", z, r);
    Ok(true)
}

struct Stats {
    reopens: u64,
    /// The times either store's upkeep thread gave its forms up,
    /// summed over the store's opens: what
    /// says a run under `ZFUZZ_KEEPONE` reached the path it is for.
    abandons: u64,
    /// Partitions left with no key whose range a neighbour took
    /// (`Db::ranges_given`), summed as `abandons` is.
    given: u64,
    /// The outputs either store's merges ended ahead of a key short of
    /// the limit (`Db::merge_cap_cuts`), summed as `abandons` is: what says
    /// a run under `ZFUZZ_OPTVARY` reached the cut.
    cuts: u64,
    /// The times a segment's writer went from holding its blocks to holding
    /// its records or back (`Db::writer_turns`), summed as `cuts` is, over
    /// both stores' opens.
    turns: u64,
    /// The times either store's own cache budget bound
    /// (`Options::scan_cache_auto`), summed as `abandons` is: what says a
    /// run under `ZFUZZ_AUTOCACHE` reached the binding.
    bindings: u64,
    /// Partition merges started beside another in flight, summed as
    /// `abandons` is: what says a run under `ZFUZZ_MERGEPAR` reached them.
    beside: u64,
    /// Drains that found a merge in flight and owed its landing what they
    /// would schedule (`SealWaits::drains_owed`), summed as `beside`.
    owed: u64,
    /// Under a cipher: the megabytes of plaintext the `z` store's cache
    /// gave back and the chunks it decrypted, summed over the store's
    /// opens. What says a run under a small cache read through one.
    evicted: u64,
    fills: u64,
    /// The files the `z` store kept in its data file and the times it
    /// wrote over room a file had given back, summed over its opens: what
    /// says a run under `ZFUZZ_ONEFILE` was of a store in one file.
    one: u64,
    /// Partitions either store held with a fence longer than a word, and
    /// of those the ones a directory holds under a shorter name than
    /// their own, as each close and the seed's end found them: what says
    /// a range cut between keys that agree past sixteen bytes.
    tailed: [u64; 2],
    /// The segments the `z` store's reopens left their key sections'
    /// checks to their reads (`Db::segments_checked_as_read`): what says a
    /// run under `ZFUZZ_KEYCHECK` read through those checks.
    lazy: u64,
    /// And of those, the segments returned to the plain mapping once their
    /// pieces were verified (`Db::key_check_counts`), at the opens' ends.
    returned: u64,
    /// Whether a reopen left a piece to the reads.
    routed: u64,
    /// The reads and scans the `z` store answered through a form file,
    /// summed over its opens: what says a run with the compact form
    /// forced read through one.
    zreads: u64,
    /// The `z` store's switches between the block path and the merge path
    /// with no forms (`Options::scan_forms_off_unreused`), summed as
    /// `abandons` is: what says a run under `ZFUZZ_FORMSOFF` switched.
    switches: u64,
    /// Sparse forms either store kept across a partition's rewrite with
    /// their cuts resolved again (`Options::rebase_recuts_sparse`), summed
    /// as `abandons` is: what says a run with the cache on reached them.
    recuts: u64,
    /// Copies of partitions' ordered-index heads either store made, and
    /// gave back (`Options::heads_owned`), summed as `abandons` is: what
    /// says a run under `ZFUZZ_CENSUS` or `ZFUZZ_ZPAGES` reached them.
    heads: [u64; 2],
    /// The bytes of frames either store's log dropped unwritten behind a
    /// durable seal, and wrote out at a spill (`SyncPolicy::Explicit`),
    /// summed as `abandons` is: what says a run under `ZFUZZ_OPTVARY`
    /// reached each.
    held: [u64; 2],
    /// The point reads either store's writer answered by the two-source
    /// read, by a layered read, and of those by the one that places its
    /// sources first (`Reader::point_lean_reads`), summed
    /// as `abandons` is: what says a range reached each, since the general
    /// read answers every key they decline and the model cannot tell.
    reads: [u64; 3],
    /// Through either store's form files: groups a point read decoded in
    /// part, groups the memo took at a second touch, reads the key table
    /// sent to their record, groups a walk decoded into its own buffer and
    /// of those the groups decoded in part (`Options::zpages_point_part`,
    /// `zpages_point_keys`, a walk's first touch, a walk's partial decode),
    /// summed as `recuts` is: what says a run under `ZFUZZ_ZPAGES` reached
    /// each; then two slots no count fills now; then the times a writer took
    /// its forms back at a commit, its reading of the scans gone stale
    /// (`Options::scan_forms_off_stale_writes`), what says a run under
    /// `ZFUZZ_FORMSOFF` reached that exit; then the fence entries the
    /// cursors stepped to with no search (`Options::zpages_cursor_steps`),
    /// what says a run under `ZFUZZ_OPTVARY` and `ZFUZZ_ZPAGES` reached the
    /// step; then the block boundaries a bounds walk placed by a head and
    /// the landings that left their bounds (`Options::bounds_by_heads`,
    /// `land_bounds_read`), what says a run under `ZFUZZ_OPTVARY` reached
    /// each, the second with `ZFUZZ_FORMSOFF`; then the merges started
    /// past `merge_parallel` in a stretch of writes nobody read
    /// (`Options::merge_parallel_quiet`); then the merges' outputs given
    /// the key sequence of the partition they rewrote, and the patches and
    /// the scans' starts a copy took at a rank
    /// (`Options::identity_by_keys`), what says a run with the cache on
    /// carried a copy's claim across a merge and used it; then the copies
    /// packed into one stream of fixed-size records at their build and
    /// the packed copies a patch unpacked (`Options::copy_packed`).
    point: [u64; 18],
    /// The puts the `z` store overwrote where the value lay
    /// (`Options::put_in_place`), summed over its opens as `kept` is: what
    /// says a run under `ZFUZZ_OPTVARY` reached the overwrite.
    in_place: u64,
    /// Under `ZFUZZ_SHARE`, the shared tables the `z` store installed, the
    /// one of the two that overwrites its puts.
    z_shared: u64,
    /// Under `ZFUZZ_SHARE`, both stores' shared tables installed, left at
    /// a commit and left at a seal (`Db::share_counts`), summed over their
    /// opens as `kept` is, the writes the seed made through handles, and
    /// the live tables scans closed with no handle writing and settled
    /// (`Reader::share_idle_counts`), and of those closes the ones made
    /// while the handles were alive and idle: what says a run reached the
    /// flips it is for.
    share: [u64; 7],
    /// Under `ZFUZZ_SHARE`, the conditional writes the seed made
    /// (`cond_write`): the writer's applied and refused, a transaction's
    /// applied and refused, a handle's applied and refused, and a handle's
    /// read-modify-writes.
    cond: [u64; 7],
    /// The `z` store's stride form under `ZFUZZ_STRIDE`.
    stride: StrideStats,
    /// The stores walked end to end a page at a time (`Reader::scan_page`),
    /// and of those walks the ones over a key the model holds deleted
    /// whose record a source still holds unsealed, in a piece, and in a
    /// partition with the delete above it: what says the pages met the
    /// deletes in each place.
    paged: [u64; 4],
    /// Under `ZFUZZ_ROLLBACK`: the batches dropped by a rollback, by a
    /// commit whose log write failed on either store, and by a refused
    /// write, and the batches the stores dropped out of a live table
    /// (`SealWaits::batches_dropped`).
    rolled: [u64; 5],
    /// Under `ZFUZZ_ROLLBACK`: the steps of the segment work failed on a
    /// store and answered, by kind (`SEAL_STEPS`), and those armed whose
    /// step the store never came to before its reopen.
    seal_steps: [u64; 4],
    seal_steps_unreached: [u64; 4],
    /// Of those, a seal's step failed on both stores of a seed whose held
    /// log builds no frames, and the model taken back to the flush ahead.
    seal_steps_frameless: u64,
    /// Of those, a manifest slot's fdatasync failed in a seed whose held
    /// log builds no frames, by how many of the two stores the slot that
    /// failed was not the step's batch's (`SealStep::back`).
    seal_slots_back: [u64; 3],
    /// The cursors held across a commit and read after it, the
    /// transactions committed and aborted, the checkpoints opened and
    /// scanned, and the checks through a handle that reads the staged batch
    /// with one staged (`Beside`); the batches of appends and of puts
    /// written in one call (`write_batch`); and the reopens under other
    /// options (`open_both`).
    aside: [u64; 8],
    /// Under `ZFUZZ_ROLLBACK`, the dropped batches that had overwritten a
    /// put's value where it lay (`Cfg::in_place`), whose table is made again
    /// from the log's frames.
    placed_drops: u64,
    /// Under `ZFUZZ_ROLLBACK`: the checkpoints made of a store whose live
    /// table held nothing but a batch dropped where it lay.
    drops_copied: u64,
    /// Whether it came to the reopen that is a drop over commits held, in a
    /// seed that owes one (`Power::owes_drop`).
    held_due: u64,
    /// With power cuts (`power_on`): the cuts, the ones laid torn, the
    /// ones whose stores reopened short of the last commit made, and the
    /// reopens that dropped the stores with no cut and compared them whole,
    /// and of those the ones where a store held commits unwritten, which
    /// its drop writes out (`SyncPolicy::Explicit`).
    power: [u64; 5],
}

/// What the stride form did in a seed (`ZCounts`' stride counts), summed
/// over the `z` store's opens as `recuts` is, but for the files, the most
/// partitions a stride file served at once at any of the counts.
#[derive(Clone, Debug, Default)]
struct StrideStats {
    builds: u64,
    files: u64,
    /// Point reads a stride file answered, the values its cursor handed
    /// over, and the value pages checked against the row at a first touch.
    reads: u64,
    cursor: u64,
    checks: u64,
    /// The builds that asked for the stride form and declined it, by
    /// reason, in `ZCounts::stride_declines`' order.
    declines: Vec<u64>,
    /// The form's failures of any kind: reads that fell back to the raw
    /// form after a check, attaches refused as damaged or as another
    /// segment's, builds that failed, and files or pages found damaged.
    /// None is a wrong answer, which the model would see; each is a form
    /// file the store could not serve from, which a seed should not make.
    failures: u64,
    /// Form files built of either body, and the partitions whose values
    /// lie in blocks, which neither body holds: under `ZStride::Forced` the
    /// stride form's decline for a run in a block is counted there, once
    /// (`ZCounts::declined_block_backed`), and a seed whose values are past
    /// the inline limit reaches no stride file for that reason.
    form_builds: u64,
    block_backed: u64,
    /// Partitions moved into the stride form while served and out of it
    /// (`ZFUZZ_CONVERT`).
    converts: u64,
    converts_back: u64,
    /// The stride builds that made a sparse file (`ZFUZZ_SPARSE`).
    sparse: u64,
}

impl StrideStats {
    fn add(&mut self, c: &supdb::db::ZCounts) {
        self.form_builds += c.builds;
        self.block_backed += c.declined_block_backed;
        self.converts += c.stride_converts;
        self.converts_back += c.stride_converts_back;
        self.sparse += c.stride_sparse_builds;
        self.builds += c.stride_builds;
        self.files = self.files.max(c.stride_files);
        self.reads += c.stride_reads;
        self.cursor += c.stride_cursor_reads;
        self.checks += c.stride_page_checks;
        if self.declines.len() < c.stride_declines.len() {
            self.declines.resize(c.stride_declines.len(), 0);
        }
        for (s, d) in self.declines.iter_mut().zip(c.stride_declines) {
            *s += d;
        }
        self.failures += c.fallbacks
            + c.rejected_damage
            + c.rejected_identity
            + c.build_failed
            + c.damaged
            + c.bad_pages;
    }

    fn merge(&mut self, o: &StrideStats) {
        self.builds += o.builds;
        self.files += o.files;
        self.reads += o.reads;
        self.cursor += o.cursor;
        self.checks += o.checks;
        if self.declines.len() < o.declines.len() {
            self.declines.resize(o.declines.len(), 0);
        }
        for (s, d) in self.declines.iter_mut().zip(&o.declines) {
            *s += d;
        }
        self.failures += o.failures;
        self.form_builds += o.form_builds;
        self.block_backed += o.block_backed;
        self.converts += o.converts;
        self.converts_back += o.converts_back;
        self.sparse += o.sparse;
    }
}

impl std::fmt::Display for StrideStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "form builds {} block-backed {}, moved in {} out {}, \
             stride builds {} (sparse {}) files {} reads {} cursor {} \
             page checks {} failures {}, \
             declines [shape, holes, values, width, tomb, block, small, readback, deferred] {:?}",
            self.form_builds,
            self.block_backed,
            self.converts,
            self.converts_back,
            self.builds,
            self.sparse,
            self.files,
            self.reads,
            self.cursor,
            self.checks,
            self.failures,
            self.declines
        )
    }
}

/// Whether the `z` store's served partitions are asked to change form as
/// the seed runs (`ZFUZZ_CONVERT`, with the stride form forced).
fn convert_on() -> bool {
    stride_on() && env_flag("ZFUZZ_CONVERT")
}

/// A store's point-read and walk counts through its form files, added to
/// the seed's.
fn count_point(st: &mut Stats, db: &Db) {
    let c = db.zpage_counts();
    st.point[0] += c.point_parts;
    st.point[1] += c.point_admits;
    st.point[2] += c.point_key_hits;
    st.point[3] += c.walk_owned;
    st.point[4] += c.walk_parts;
    st.point[7] += db.forms_off_stale_exits();
    st.point[8] += c.cursor_steps;
    st.point[9] += c.bounds_by_head;
    st.point[10] += c.land_bounds_left;
    st.point[11] += db.seal_waits().merges_quiet;
    // The merges' outputs of their partitions' keys, and the patches and
    // the scans' starts a copy took at a rank (`Options::identity_by_keys`).
    st.point[12] += db.seal_waits().keyseqs_kept;
    st.point[13] += db.copy_patches()[0];
    st.point[14] += db.copy_starts()[0];
    // The copies packed into one stream at their build and the packed
    // copies a patch unpacked (`Options::copy_packed`).
    let packs = db.copy_packs();
    st.point[15] += packs[0];
    st.point[16] += packs[1];
    // The seals' pieces laid a batch of records at a time
    // (`Options::seal_lays_runs`).
    st.point[17] += db.seal_waits().seal_laid;
}

/// Under `ZFUZZ_CENSUS`, the store read as out of core: the census gate,
/// which a store whose form is forced does not take.
fn census_gate(db: &Db, forced: bool) {
    if env_flag("ZFUZZ_CENSUS") && !forced {
        db.zgate_set(1);
    }
}

/// A store's heads copies made and given back, added to the seed's.
fn count_heads(st: &mut Stats, db: &Db) {
    let (made, given, _) = db.heads_owned_counts();
    st.heads[0] += made;
    st.heads[1] += given;
    let h = db.wal_held();
    st.held[0] += h.dropped;
    st.held[1] += h.spilled;
    let (lone, layered) = db.point_lean_reads();
    st.reads[0] += lone;
    st.reads[1] += layered;
    st.reads[2] += db.point_placed_reads();
}

/// The two stores' counts of this open added to the seed's, ahead of the
/// drop or the close that ends it.
fn bank(st: &mut Stats, (z, dz): (&Db, &std::path::Path), (r, dr): (&Db, &std::path::Path)) {
    count_share(st, z, r);
    for (d, dir) in [(z, dz), (r, dr)] {
        st.abandons += d.stats().upkeep_abandons;
        st.cuts += d.merge_cap_cuts();
        st.turns += d.writer_turns();
        st.bindings += d.stats().reader.cache_bindings;
        st.beside += d.seal_waits().merges_beside;
        st.owed += d.seal_waits().drains_owed;
        st.given += d.ranges_given();
        st.recuts += d.stats().forms_recut;
        count_tailed(st, d, dir);
        count_point(st, d);
        count_heads(st, d);
    }
    if let Some(c) = z.cipher_counts() {
        st.evicted += c.cache.evicted_units;
        st.fills += c.cache.fills;
    }
    if let Some(c) = z.stats().one {
        st.one += c.files + c.reused;
    }
    st.zreads += z.zpage_counts().reads + z.zpage_counts().scans;
    st.switches += z.forms_off_counts()[..2].iter().sum::<u64>();
    st.in_place += z.puts_in_place();
    st.stride.add(&z.zpage_counts());
    st.returned += z.key_check_counts()[0];
}

/// Both stores opened at a seed's directories after `why`, set as the
/// seed's stores are, some of them but for the options a store may be
/// opened again under, and counted.
fn open_both(
    cfg: &Cfg,
    (dz, dr): (&std::path::Path, &std::path::Path),
    why: &str,
    st: &mut Stats,
) -> Result<(Db, Db), String> {
    let mut now = [opts_z(cfg), opts(cfg)];
    // Some under other options than the stores were written with, by a
    // generator of their own: the sizes a seal and a merge go by, and what
    // a flush makes of its pieces.
    let mut rng = Rng::new(cfg.seal_bytes as u64 ^ (STEP.get() as u64) << 20 ^ st.reopens << 40);
    if rng.chance(25) {
        st.aside[7] += 1;
        let (up, l0, promote, flush) = (
            rng.chance(50),
            1 + rng.below(4),
            rng.chance(50),
            rng.chance(50),
        );
        for o in &mut now {
            o.seal_bytes = if up {
                o.seal_bytes * 2
            } else {
                o.seal_bytes / 2
            };
            o.l0_trigger = l0;
            o.promote = promote;
            o.partition_on_flush = flush;
        }
    }
    let [oz, or] = now;
    let z = Db::open(dz, oz).map_err(|e| format!("open z after {why}: {e}"))?;
    let r = Db::open(dr, or).map_err(|e| format!("open r after {why}: {e}"))?;
    set_both(cfg, &z, &r);
    st.reopens += 1;
    st.lazy += z.segments_checked_as_read();
    Ok((z, r))
}

/// What a test sets on a store of the seed's once it stands.
fn set_both(cfg: &Cfg, z: &Db, r: &Db) {
    z.set_merge_cut_bytes(cfg.merge_cut);
    r.set_merge_cut_bytes(cfg.merge_cut);
    census_gate(z, zpages_forced());
    census_gate(r, false);
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<String>()
        .cloned()
        .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_default()
}

/// The seed whose configuration every seed runs under `ZFUZZ_PIN_CFG`.
fn pinned() -> Option<u64> {
    env_u64("ZFUZZ_PIN_CFG")
}

/// " (cfg of seed n)" where the configuration is pinned, for the lines
/// that name a seed's configuration.
fn pin_note() -> String {
    pinned().map_or_else(String::new, |p| format!(" (cfg of seed {p})"))
}

/// A seed's configuration and the generator its operations are drawn
/// from, past its own configuration's draws. Under `ZFUZZ_PIN_CFG` the
/// configuration is the pinned seed's, drawn from a generator of its own,
/// and the seed's own is drawn all the same and thrown away, so that the
/// operations are the ones the seed draws unpinned: the pinned seed runs as
/// it does without the pin, and every other seed is another schedule of
/// its shape.
fn seed_draws(seed: u64, want_cache: bool) -> (Cfg, Rng) {
    let mut rng = Rng::new(seed);
    let own = pick_cfg(&mut rng, want_cache);
    let mut cfg = match pinned() {
        Some(p) => pick_cfg(&mut Rng::new(p), want_cache),
        None => own,
    };
    // `ZFUZZ_SHARE=all`: every seed holds its log with no frames, over
    // whatever it drew, so that every seed's stores can share.
    if share_mode() == 2 {
        cfg.sync = SyncPolicy::Explicit;
        cfg.held_frames = false;
        // A quarter of them overwrite puts, for which the writer's own ask
        // for the shared table as a handle's writes do.
        let of = pinned().unwrap_or(seed);
        cfg.in_place = Rng::new(of ^ 0x5AA2_E0D3_0000_0009).chance(25);
    }
    // Under `ZFUZZ_ROLLBACK` a seed whose held log builds no frames puts
    // nothing in place: such a store's puts go to a shared table, which
    // drops no batch (`shares`). Most whose log builds them do, so that a
    // batch dropped there has its table made again from the log.
    if env_flag("ZFUZZ_ROLLBACK") && share_mode() == 0 {
        let of = pinned().unwrap_or(seed);
        cfg.in_place = matches!(cfg.sync, SyncPolicy::Explicit)
            && cfg.held_frames
            && (cfg.in_place || Rng::new(of ^ 0x5AA2_E0D3_0000_0008).chance(75));
    }
    (cfg, rng)
}

/// One seed, whose failure line carries the step it was at and the
/// configuration it drew, whether the seed failed a check, returned an
/// error or panicked. The record is the seed's from here, whatever ended
/// it, so `ZFUZZ_HISTORY` reads it after a panic as after a pass.
fn run_seed(seed: u64, want_cache: bool, verbose: bool) -> Result<Stats, String> {
    let (cfg0, _) = seed_draws(seed, want_cache);
    STEP.set(-1);
    LOG.with_borrow_mut(|l| *l = Log::default());
    let heard = common::panics::seen();
    let run = std::panic::catch_unwind(|| run_seed_inner(seed, want_cache, verbose));
    power_end();
    let at = format!(
        "[step {} of {}] [cfg {}{}]",
        STEP.get(),
        cfg0.ops,
        cfg_line(&cfg0),
        pin_note()
    );
    if verbose {
        let (n, h) = log_hash();
        eprintln!("seed {seed}: record {n} entries, draws hash {h:016x}");
    }
    if let Some(k) = switch("ZFUZZ_HISTORY").and_then(|h| unhex(&h)) {
        eprintln!("HISTORY seed {seed} {}", history(&k));
    }
    match run {
        Ok(Ok(_)) if common::panics::seen() != heard => Err(format!(
            "a thread of the store's panicked, and no step answered it {at}"
        )),
        Ok(Ok(st)) => Ok(st),
        Ok(Err(e)) => Err(format!("{e} {at}")),
        Err(p) => Err(format!("PANIC {} {at}", panic_text(p.as_ref()))),
    }
}

fn cfg_line(c: &Cfg) -> String {
    format!(
        "seal={} part={:?} l0={} inline={:?} cache={} upkeep={:?} bg={} sync={:?} frames={} big={}",
        c.seal_bytes,
        c.partition_bytes,
        c.l0_trigger,
        c.inline_bytes,
        c.cache,
        c.upkeep,
        c.bg,
        c.sync,
        c.held_frames,
        c.big
    )
}

fn run_seed_inner(seed: u64, want_cache: bool, verbose: bool) -> Result<Stats, String> {
    let (cfg, mut rng) = seed_draws(seed, want_cache);
    // A directory of its own for each range that runs beside the plain
    // one over the same seeds: under a cipher, under one with a cache too
    // small for its stores, and under that with the compact form forced.
    let tag = format!(
        "s{seed}{}{}",
        match (CIPHER.get(), CIPHER_CACHE.get()) {
            (false, _) => "",
            (true, 0) => "c",
            (true, _) => "cs",
        },
        if ZPAGES.get() { "z" } else { "" }
    );
    let (dz, dr) = (
        common::scratch(&format!("{tag}-z")),
        common::scratch(&format!("{tag}-r")),
    );
    if verbose {
        eprintln!("seed {seed}{}: {cfg:?}", pin_note());
    }
    // With power cuts the layer watches both directories from before the
    // stores are made, and the first cut is armed once both are.
    let power = power_on();
    #[cfg(target_os = "linux")]
    if power {
        power_begin(&[&dz, &dr], &cfg, seed);
    }
    let mut z = Db::create(&dz, opts_z(&cfg)).map_err(|e| format!("create z: {e}"))?;
    let mut r = Db::create(&dr, opts(&cfg)).map_err(|e| format!("create r: {e}"))?;
    set_both(&cfg, &z, &r);
    power_arm();
    let mut model: Model = BTreeMap::new();
    let mut staged: Vec<Op> = Vec::new();
    let mut pool = match &cfg.stride {
        Some(s) => s.pool(&mut rng, cfg.keys),
        None => key_pool(&mut rng, cfg.keys),
    };
    // Under `ZFUZZ_STRIDE`, every key of the pool written once before the
    // steps in most seeds, in key order -- a direct run past the store's
    // greatest -- or shuffled, and made partitions in most of those.
    if let Some(s) = cfg.stride.as_ref().filter(|s| s.preload) {
        let mut order = pool.clone();
        if !s.ordered {
            for i in (1..order.len()).rev() {
                order.swap(i, rng.below(i + 1));
            }
        }
        for (i, k) in order.iter().enumerate() {
            write(
                Op::Append(k.clone(), s.value(&mut rng)),
                &mut staged,
                &mut z,
                &mut r,
            );
            if i % 97 == 96 || i + 1 == order.len() {
                commit_both(&mut z, &mut r, &mut model, &mut staged)?;
            }
        }
        if rng.chance(70) {
            z.flush().map_err(|e| format!("flush z: {e}"))?;
            r.flush().map_err(|e| format!("flush r: {e}"))?;
            power_promise(&model);
            note_event("flush", &z, &r);
        }
    }
    let mut hi = 0u64;
    let mut handles: Vec<Handle> = Vec::new();
    let mut st = Stats {
        reopens: 0,
        tailed: [0; 2],
        lazy: 0,
        returned: 0,
        routed: 0,
        abandons: 0,
        given: 0,
        cuts: 0,
        turns: 0,
        bindings: 0,
        beside: 0,
        owed: 0,
        evicted: 0,
        fills: 0,
        one: 0,
        zreads: 0,
        switches: 0,
        in_place: 0,
        z_shared: 0,
        share: [0; 7],
        cond: [0; 7],
        recuts: 0,
        heads: [0; 2],
        held: [0; 2],
        reads: [0; 3],
        point: [0; 18],
        stride: StrideStats::default(),
        paged: [0; 4],
        rolled: [0; 5],
        seal_steps: [0; 4],
        seal_steps_unreached: [0; 4],
        seal_steps_frameless: 0,
        seal_slots_back: [0; 3],
        aside: [0; 8],
        placed_drops: 0,
        drops_copied: 0,
        held_due: 0,
        power: [0; 5],
    };
    let mut fails: Vec<String> = Vec::new();
    let mut absent = absent_around(&pool, &mut rng);

    let all_probe = |pool: &[Vec<u8>], absent: &[Vec<u8>]| -> Vec<Vec<u8>> {
        pool.iter().chain(absent.iter()).cloned().collect()
    };

    let scan_every = env_flag("ZFUZZ_SCANEVERY");
    let heads_flip = env_flag("ZFUZZ_HEADSFLIP") && env_flag("ZFUZZ_ZPAGES");
    let convert = convert_on();
    // `ZFUZZ_SHARE`: the handles the seed writes through, one a store, and
    // the generator that claims them, drops them and draws their writes,
    // apart from the seed's own so that none of its draws moves.
    let sharing = shares(&cfg);
    let mut share_rng = Rng::new(seed ^ 0x5AA2_E0D3_0000_0001);
    // And the conditional writes', apart from both.
    let mut cond_rng = Rng::new(seed ^ 0x5AA2_E0D3_0000_0002);
    let mut writers: Option<(Reader, Reader)> = None;
    // Whether the handles are alive and idle, as a pool's that wrote and
    // now only read: none of their writes is drawn, and the scans beside
    // them may close the table (`Reader::leave_idle`). Drawn apart from
    // the handles' generator, so that none of its draws moves either, and
    // with the closes counted from where the stretch began.
    let mut idle_rng = Rng::new(seed ^ 0x5AA2_E0D3_0000_0003);
    let mut idle = false;
    let mut idle_from = 0u64;
    // `ZFUZZ_ROLLBACK`: the generator of the batches dropped, apart from
    // the others. Not beside a shared table, which stages nothing.
    let rolling = env_flag("ZFUZZ_ROLLBACK") && !sharing;
    let mut roll_rng = Rng::new(seed ^ 0x5AA2_E0D3_0000_0004);
    // And the steps of the segment work failed, apart from them all.
    let mut seal_rng = Rng::new(seed ^ 0x5AA2_E0D3_0000_0006);
    // And the ranges deleted whole, apart from them all: wide enough to
    // leave partitions with no key, whose ranges go to a neighbour.
    let mut wide_rng = Rng::new(seed ^ 0x5AA2_E0D3_0000_0009);
    // What the seed holds and does beside its steps.
    let mut beside = Beside {
        rng: Rng::new(seed ^ 0x5AA2_E0D3_0000_0007),
        cursor: None,
        dirty: None,
    };
    // The puts `z` had overwritten in place when nothing was last staged.
    let mut placed = 0;
    for step in 0..cfg.ops as u64 {
        STEP.set(step as i64);
        // By the step and not by a draw: every seed's stream stays as it
        // was.
        if heads_flip && step.is_multiple_of(37) {
            z.zgate_set(if (step / 37) % 2 == 0 { 1 } else { 2 });
        }
        if convert && step.is_multiple_of(29) {
            z.zpages_convert_ask((step / 29) as usize);
        }
        if staged.is_empty() {
            placed = z.puts_in_place();
        }
        if wide_rng.chance(1) {
            let ends = [0, 1].map(|_| &pool[wide_rng.below(pool.len())]);
            let (lo, hi) = (ends[0].min(ends[1]).clone(), ends[0].max(ends[1]).clone());
            let keys: Vec<Vec<u8>> = model.range(lo..hi).map(|(k, _)| k.clone()).collect();
            for k in keys {
                write(Op::Delete(k), &mut staged, &mut z, &mut r);
            }
        }
        let k = pool[rng.below(pool.len())].clone();
        if let Some(s) = &cfg.stride {
            let ops = s.ops(&mut rng, &k);
            if ops.len() > 1 && beside.rng.chance(50) {
                st.aside[5] += 1;
                write_batch(ops, &mut staged, &mut z, &mut r);
            } else {
                for op in ops {
                    write(op, &mut staged, &mut z, &mut r);
                }
            }
        } else {
            match rng.below(100) {
                // A seed whose `z` overwrites its puts makes a fifth of its
                // writes puts of one length, out of the appends' share, so
                // that a put meets a put's value it can overwrite.
                0..=19 if cfg.in_place => {
                    let v = format!("{:08}", rng.below(100_000_000)).into_bytes();
                    write(Op::Put(k.clone(), v), &mut staged, &mut z, &mut r);
                }
                0..=44 => {
                    let v = value(&mut rng, step, cfg.big);
                    write(Op::Append(k.clone(), v), &mut staged, &mut z, &mut r);
                }
                45..=52 => {
                    let mut run = Vec::new();
                    for _ in 0..2 + rng.below(8) {
                        let v = if rng.chance(50) {
                            // a fixed width run
                            ((rng.below(1 << 16)) as u32).to_le_bytes().to_vec()
                        } else {
                            value(&mut rng, step, cfg.big)
                        };
                        run.push(Op::Append(k.clone(), v));
                    }
                    if beside.rng.chance(50) {
                        st.aside[5] += 1;
                        write_batch(run, &mut staged, &mut z, &mut r);
                    } else {
                        for op in run {
                            write(op, &mut staged, &mut z, &mut r);
                        }
                    }
                }
                53..=60 => write(Op::Delete(k.clone()), &mut staged, &mut z, &mut r),
                61..=65 if !env_flag("ZFUZZ_NOPUT") => {
                    let v = value(&mut rng, step, cfg.big);
                    let put = Op::Put(k.clone(), v);
                    if beside.rng.chance(50) {
                        // Beside puts of other keys, the same one among them
                        // as it may be.
                        let mut run = vec![put];
                        for _ in 0..1 + beside.rng.below(4) {
                            let k = pool[beside.rng.below(pool.len())].clone();
                            run.push(Op::Put(k, value(&mut beside.rng, step, cfg.big)));
                        }
                        st.aside[6] += 1;
                        write_batch(run, &mut staged, &mut z, &mut r);
                    } else {
                        write(put, &mut staged, &mut z, &mut r);
                    }
                }
                _ => {}
            }
        }
        // A seed that shares and overwrites: its handles dropped now and
        // then, and a few puts made in each of three batches, the first in the
        // writer's own table and the others in the shared one it asked for,
        // with no handle beside it. The last batch is left staged, for
        // whatever the seed does next to meet it so.
        if sharing && cfg.in_place && !z.live_shared() && share_rng.chance(5) {
            writers = None;
            handles.clear();
            (beside.cursor, beside.dirty) = (None, None);
            let few: Vec<Vec<u8>> = (0..3)
                .map(|_| pool[share_rng.below(pool.len())].clone())
                .collect();
            for _ in 0..3 {
                commit_both(&mut z, &mut r, &mut model, &mut staged)?;
                for k in &few {
                    let v = format!("{:08}", share_rng.below(100_000_000)).into_bytes();
                    write(Op::Put(k.clone(), v), &mut staged, &mut z, &mut r);
                }
            }
        }
        if sharing {
            if share_rng.chance(4) {
                match writers.take() {
                    Some(_) => note_event("writers dropped", &z, &r),
                    None => {
                        // Half as handles claimed to write (`Db::writer`),
                        // whose claim commits what is staged and installs
                        // the shared table there; half as handles whose
                        // first write asks for it.
                        let (wz, wr) = if share_rng.chance(50) {
                            let w = (
                                z.writer().map_err(|e| format!("writer: {e}"))?,
                                r.writer().map_err(|e| format!("writer: {e}"))?,
                            );
                            land(&mut model, &mut staged);
                            power_mark(&model);
                            note_commit("writer claim", &z, &r);
                            w
                        } else {
                            (
                                z.reader().map_err(|e| format!("reader: {e}"))?,
                                r.reader().map_err(|e| format!("reader: {e}"))?,
                            )
                        };
                        writers = Some((wz, wr));
                        idle = false;
                        note_event("writers claimed", &z, &r);
                    }
                }
            }
            let closes =
                |z: &Db, r: &Db| z.stats().reader.share_closed + r.stats().reader.share_closed;
            if writers.is_some() && idle_rng.chance(10) {
                idle = !idle;
                idle_from = closes(&z, &r);
                note_event(
                    if idle {
                        "writers idle"
                    } else {
                        "writers writing"
                    },
                    &z,
                    &r,
                );
            }
            if writers.is_some() && idle {
                let now = closes(&z, &r);
                st.share[6] += now.saturating_sub(idle_from);
                idle_from = now;
            }
            // The draw only beside a handle, as the claim's is every step,
            // and made while the handles are idle too.
            let write = writers.is_some() && share_rng.chance(40) && !idle;
            if let (true, Some((wz, wr))) = (write, writers.as_ref()) {
                let k = pool[share_rng.below(pool.len())].clone();
                let op = match share_rng.below(10) {
                    // Of one length, so that a put meets a put's value it
                    // overwrites where it lies.
                    0..=3 => Op::Put(
                        k,
                        format!("{:08}", share_rng.below(100_000_000)).into_bytes(),
                    ),
                    4..=5 => Op::Put(k, value(&mut share_rng, step, cfg.big)),
                    6..=7 => Op::Append(k, value(&mut share_rng, step, cfg.big)),
                    _ => Op::Delete(k),
                };
                // A handle's write is no part of a batch: what is staged
                // commits first, and the write is in the model as it lands.
                commit_both(&mut z, &mut r, &mut model, &mut staged)?;
                handle_write(&mut z, wz, &op).map_err(|e| format!("z handle write: {e}"))?;
                handle_write(&mut r, wr, &op).map_err(|e| format!("r handle write: {e}"))?;
                note(Rec::Write {
                    step: STEP.get(),
                    op: op.clone(),
                });
                apply(&mut model, &op);
                power_mark(&model);
                note_commit("commit", &z, &r);
                st.share[3] += 1;
                if share_rng.chance(15) {
                    let sample: Vec<Vec<u8>> = (0..6)
                        .map(|_| pool[share_rng.below(pool.len())].clone())
                        .chain(std::iter::once(op_key(&op).to_vec()))
                        .collect();
                    check_keys("z writing handle", wz, &model, &sample, &mut fails);
                    check_keys("r writing handle", wr, &model, &sample, &mut fails);
                    check_keys("z writer, shared", &z, &model, &sample, &mut fails);
                    check_keys("r writer, shared", &r, &model, &sample, &mut fails);
                }
            }
            if cond_rng.chance(8) {
                cond_write(
                    &mut cond_rng,
                    &pool,
                    step,
                    cfg.big,
                    (&mut z, &mut r),
                    &mut model,
                    &mut staged,
                    writers.as_ref(),
                    &mut st.cond,
                    &mut fails,
                )?;
            }
        }
        if rolling && roll_rng.chance(5) {
            // In a seed that puts in place, one such put more in half of
            // the batches: over a put of its length, committed first.
            if cfg.in_place && roll_rng.chance(50) {
                let k = pool[roll_rng.below(pool.len())].clone();
                for _ in 0..2 {
                    commit_both(&mut z, &mut r, &mut model, &mut staged)?;
                    placed = z.puts_in_place();
                    let v = format!("{:08}", roll_rng.below(100_000_000)).into_bytes();
                    write(Op::Put(k.clone(), v), &mut staged, &mut z, &mut r);
                }
            }
            let (over, was) = (z.puts_in_place() > placed, z.seal_waits().batches_dropped);
            let ran = drop_batch(
                &mut roll_rng,
                (&mut z, &mut r),
                &mut model,
                &mut staged,
                &mut st.rolled,
                true,
            )?;
            if over && !ran && z.seal_waits().batches_dropped > was {
                st.placed_drops += 1;
            }
            // Nothing of the dropped batch is read, through the writers
            // or through a handle at its latest.
            let sample: Vec<Vec<u8>> = (0..8)
                .map(|_| pool[roll_rng.below(pool.len())].clone())
                .collect();
            check_keys("z writer, after a drop", &z, &model, &sample, &mut fails);
            check_keys("r writer, after a drop", &r, &model, &sample, &mut fails);
            for (i, h) in handles.iter().enumerate() {
                if h.snap.is_none() {
                    check_keys(
                        &format!("handle {i} after a drop"),
                        &h.r,
                        &model,
                        &sample,
                        &mut fails,
                    );
                }
            }
            // A checkpoint right after a drop, the last thing the live table
            // took since its drain: what the drop left there is no key of the
            // store's.
            if !under_cipher() && roll_rng.chance(40) {
                commit_both(&mut z, &mut r, &mut model, &mut staged)?;
                z.flush()
                    .map_err(|e| format!("flush z before a drop: {e}"))?;
                let was = z.seal_waits();
                z.append(&pool[roll_rng.below(pool.len())], b"dropped");
                z.rollback().map_err(|e| format!("rollback z: {e}"))?;
                let now = z.seal_waits();
                if now.batches_dropped > was.batches_dropped
                    && now.tables_remade == was.tables_remade
                    // Not a run's, which leaves an empty table.
                    && z.live_table_bytes() > 0
                {
                    st.drops_copied += 1;
                }
                let root = common::scratch(&format!("{tag}-dck"));
                let ck = root.join("ck");
                z.checkpoint(&ck)
                    .map_err(|e| format!("a checkpoint of z after a drop: {e}"))?;
                note_event("checkpoint z after a drop", &z, &r);
                let c = Db::open(&ck, opts_z(&cfg))
                    .map_err(|e| format!("open a checkpoint of z after a drop: {e}"))?;
                check_keys(
                    "z's checkpoint after a drop",
                    &c,
                    &model,
                    &sample,
                    &mut fails,
                );
                drop(c);
                let _ = std::fs::remove_dir_all(&root);
            }
        }
        // A step of the segment work failed on both stores, answered as
        // its kind is (`seal_step`), and the stores reopened: every
        // commit the model holds is there, a power cut aside. A seed whose
        // held log builds no frames owes one of a seal's steps, and makes it
        // half way where none was drawn before.
        let owed = rolling
            && !cfg.held_frames
            && st.seal_steps_frameless == 0
            && step >= cfg.ops as u64 / 2;
        if rolling && (seal_rng.below(1000) < 2 || owed) {
            let SealStep {
                kind,
                reached,
                back,
                durable,
                batch,
            } = seal_step(
                &mut seal_rng,
                (&mut z, &mut r),
                &mut model,
                &mut staged,
                &pool,
                cfg.held_frames,
                owed,
            )?;
            if !cfg.held_frames && SEAL_STEPS[kind].by_seal && reached == [true, true] {
                st.seal_steps_frameless += 1;
            }
            for hit in reached {
                if hit {
                    st.seal_steps[kind] += 1;
                } else {
                    st.seal_steps_unreached[kind] += 1;
                }
            }
            handles.clear();
            writers = None;
            beside.cursor = None;
            beside.dirty = None;
            bank(&mut st, (&z, &dz), (&r, &dr));
            drop(z);
            drop(r);
            let what = format!("a failed {}", SEAL_STEPS[kind].step);
            (z, r) = open_both(&cfg, (&dz, &dr), &what, &mut st)?;
            note_event(format!("reopen after {what}"), &z, &r);
            let probe = all_probe(&pool, &absent);
            let held = |b: bool| if b { &durable } else { &model };
            check_keys(
                &format!("z, after {what}"),
                &z,
                held(back[0]),
                &probe,
                &mut fails,
            );
            check_keys(
                &format!("r, after {what}"),
                &r,
                held(back[1]),
                &probe,
                &mut fails,
            );
            if !cfg.held_frames && !SEAL_STEPS[kind].by_seal && reached.contains(&true) {
                st.seal_slots_back[usize::from(back[0]) + usize::from(back[1])] += 1;
            }
            // Both stores at one state again: at the flush's point where
            // both are, and otherwise the one there given the batch again,
            // to the point every store holds.
            if back == [true, true] {
                model = durable;
                power_back(&model);
            } else {
                for (b, d, name) in [(back[0], &mut z, "z"), (back[1], &mut r, "r")] {
                    if b {
                        for op in &batch {
                            make(op, d);
                        }
                        d.commit()
                            .map_err(|e| format!("{name}: the batch again after {what}: {e}"))?;
                        d.flush()
                            .map_err(|e| format!("{name}: a flush after the batch again: {e}"))?;
                    }
                }
            }
        }
        // The writer's own reads see the staged batch.
        if rng.chance(3) {
            let mut dirty = model.clone();
            for op in &staged {
                apply(&mut dirty, op);
            }
            let sample: Vec<Vec<u8>> = (0..8)
                .map(|_| pool[rng.below(pool.len())].clone())
                .collect();
            check_keys("z writer, staged", &z, &dirty, &sample, &mut fails);
            check_keys("r writer, staged", &r, &dirty, &sample, &mut fails);
            // And a handle that asks for it, and no other: not in a seed
            // whose stores share, where a write into a shared table is
            // committed as it is made.
            if let Some(h) = &beside.dirty {
                check_keys("z dirty handle, staged", h, &dirty, &sample, &mut fails);
                let (got, faults) = scan_all(h);
                let want = live(&dirty);
                if got != want || !faults.is_empty() {
                    explain_scan("z dirty handle scan", h, &got, &want);
                    fail(
                        &mut fails,
                        format!(
                            "z dirty handle scan: {} {}",
                            model_diff(&got, &want),
                            faults.join("; ")
                        ),
                    );
                }
                st.aside[4] += u64::from(!staged.is_empty());
            }
            for (i, h) in handles.iter().enumerate() {
                if h.snap.is_none() && !sharing {
                    let name = format!("handle {i} latest, beside a staged batch");
                    check_keys(&name, &h.r, &model, &sample, &mut fails);
                }
            }
        }
        // A transaction's body, over what is staged.
        if beside.rng.below(1000) < 15 {
            let done = txn_body(
                &mut beside.rng,
                &pool,
                (&mut z, &mut r),
                &mut model,
                &mut staged,
                &mut fails,
            )?;
            st.aside[if done { 1 } else { 2 }] += 1;
        }
        let commit_now = rng.chance(9);
        if commit_now {
            commit_both(&mut z, &mut r, &mut model, &mut staged)?;
            // The handles at their latest.
            for (i, h) in handles.iter().enumerate() {
                if h.snap.is_none() && rng.chance(20) {
                    let sample: Vec<Vec<u8>> = (0..6)
                        .map(|_| pool[rng.below(pool.len())].clone())
                        .collect();
                    check_keys(
                        &format!("handle {i} latest"),
                        &h.r,
                        &model,
                        &sample,
                        &mut fails,
                    );
                }
            }
        }
        // Shape-changing events, only when nothing is staged (a seal commits
        // what is staged and the model is committed here).
        let event = rng.below(1000);
        if staged.is_empty() || commit_now {
            if event < 170 {
                trace!("seed {seed} step {step}: event {event}");
            }
            match event {
                0..=29 => {
                    commit_both(&mut z, &mut r, &mut model, &mut staged)?;
                    z.seal().map_err(|e| format!("seal z: {e}"))?;
                    r.seal().map_err(|e| format!("seal r: {e}"))?;
                    note_event("seal", &z, &r);
                }
                30..=44 => {
                    commit_both(&mut z, &mut r, &mut model, &mut staged)?;
                    z.flush().map_err(|e| format!("flush z: {e}"))?;
                    r.flush().map_err(|e| format!("flush r: {e}"))?;
                    power_promise(&model);
                    note_event("flush", &z, &r);
                }
                45..=64 => {
                    z.settle().map_err(|e| format!("settle z: {e}"))?;
                    r.settle().map_err(|e| format!("settle r: {e}"))?;
                    note_event("settle", &z, &r);
                }
                65..=94 => {
                    // The builder, with or without a settle's worth of quiet.
                    z.settle().map_err(|e| format!("settle z: {e}"))?;
                    note_event("settle z", &z, &r);
                    // With the segment work inline no form file's build
                    // starts in the fuzz's stores -- the builds start at
                    // the turns of the segment work's thread's loop
                    // (`Maint::z_step`) -- so under `ZFUZZ_STRIDE` such a
                    // seed gives its partitions theirs here, on the
                    // writer's thread (`Db::zpages_settle`), or reaches no
                    // stride file at all.
                    if cfg.stride.is_some() && !cfg.bg {
                        z.zpages_settle()
                            .map_err(|e| format!("zpages settle z: {e}"))?;
                        note_event("zpages settle z", &z, &r);
                    }
                }
                95..=104 if !env_flag("ZFUZZ_NOBURST") => {
                    // An ordered burst: keys above the store's greatest, a
                    // direct run with markers in its record region.
                    let n = 5 + rng.below(80);
                    note_event(format!("burst of {n}"), &z, &r);
                    for i in 0..n {
                        let mut key = vec![0xff, 0xff, 0xff, 0xff];
                        key.extend(format!("{:08}", hi).bytes());
                        hi += 1;
                        // A run of numbers already: under `ZFUZZ_STRIDE`
                        // its values take the seed's width, so that a run
                        // a burst makes qualifies as the pool's do, and in
                        // the seeds that put them (`StrideSteer::burst_puts`)
                        // the keys leave the direct run for the hash table,
                        // whose seal flags each record a put wrote, and the
                        // piece above the partitions is promoted with its
                        // flags: a partition the stride form declines for
                        // them.
                        let op = match &cfg.stride {
                            Some(s) if s.burst_puts => Op::Put(key.clone(), s.value(&mut rng)),
                            Some(s) => Op::Append(key.clone(), s.value(&mut rng)),
                            None => Op::Append(key.clone(), value(&mut rng, step, cfg.big)),
                        };
                        write(op, &mut staged, &mut z, &mut r);
                        pool.push(key);
                        if rng.chance(15) || i + 1 == n {
                            commit_both(&mut z, &mut r, &mut model, &mut staged)?;
                        }
                    }
                    if rng.chance(70) {
                        z.flush().map_err(|e| format!("flush z: {e}"))?;
                        r.flush().map_err(|e| format!("flush r: {e}"))?;
                        power_promise(&model);
                        note_event("flush", &z, &r);
                    }
                    absent = absent_around(&pool, &mut rng);
                }
                105..=119 => {
                    if handles.len() < 4 {
                        if let Some(h) = claim(&z, &cfg)? {
                            handles.push(Handle { r: h, snap: None });
                            note_event("claim z", &z, &r);
                        }
                    }
                }
                120..=139 => {
                    // A snapshot of the committed store, held while the store
                    // changes under it.
                    commit_both(&mut z, &mut r, &mut model, &mut staged)?;
                    // Not over a shared live table, which isolates no
                    // read from a write made after it (`ZFUZZ_SHARE`).
                    if z.live_shared() {
                        note_event("no snapshot of a shared table", &z, &r);
                    } else if let Some(h) = handles.iter_mut().find(|h| h.snap.is_none()) {
                        h.r.snapshot();
                        h.snap = Some(model.clone());
                        note_event("snapshot z", &z, &r);
                    }
                }
                140..=159 => {
                    if let Some(h) = handles.iter_mut().find(|h| h.snap.is_some()) {
                        h.r.release();
                        h.snap = None;
                        note_event("release z", &z, &r);
                    }
                }
                160..=169 => {
                    // A crash or a clean close, then the reopen.
                    handles.clear();
                    writers = None;
                    beside.cursor = None;
                    beside.dirty = None;
                    bank(&mut st, (&z, &dz), (&r, &dr));
                    let every = matches!(cfg.sync, SyncPolicy::EveryN(_));
                    let synced = every && env_flag("ZFUZZ_SYNCVARY") && rng.chance(50);
                    if synced {
                        // What the sync promises: every commit before it,
                        // a run's held tail among them, kept by the crash.
                        z.sync().map_err(|e| format!("sync z: {e}"))?;
                        r.sync().map_err(|e| format!("sync r: {e}"))?;
                        // A sync commits what is staged first.
                        land(&mut model, &mut staged);
                        power_promise(&model);
                    }
                    // A store that holds its log is dropped too: what it
                    // held goes to the file as it drops, every commit of
                    // it, and the open replays them; one that syncs every
                    // few commits only once a sync has covered them.
                    let exact = !(every && !synced) && cfg.held_frames;
                    let clean = rng.chance(50) || !exact;
                    // With power cuts, a cut already taken is the crash, a
                    // segment drawn to end in a drop where one is exact ends
                    // in one (below), and otherwise half of the reopens are a
                    // crash, under every policy: what a cut loses is what no
                    // returned call promised.
                    // A seed that owes a drop over commits held has one now,
                    // a commit made for it where none is held, and another
                    // where that one filled a table, whose seal leaves none.
                    if power && power_owes_drop() {
                        st.held_due = 1;
                        let mut made = 0;
                        while z.wal_held().held == 0 || r.wal_held().held == 0 {
                            if made == 8 {
                                return Err("premise: no commit of eight was held".into());
                            }
                            let op = Op::Append(pool[0].clone(), b"held".to_vec());
                            write(op, &mut staged, &mut z, &mut r);
                            commit_both(&mut z, &mut r, &mut model, &mut staged)?;
                            made += 1;
                        }
                    }
                    // In a seed that holds its log, a drawn drop waits for a
                    // reopen that finds commits held, closing cleanly till
                    // then (a close arms nothing): a drop over nothing held
                    // tests nothing of writing them out.
                    let held_now = z.wal_held().held > 0 || r.wal_held().held > 0;
                    let drop_ready = power_drop_drawn()
                        && (!matches!(cfg.sync, SyncPolicy::Explicit) || held_now);
                    let drop_waits = exact && power_drop_drawn() && !drop_ready;
                    let clean = if power {
                        !(power_taken()
                            || (exact && drop_ready)
                            || (!drop_waits && power_chance(50)))
                    } else {
                        clean
                    };
                    // And the reopens that are no close in a segment drawn to
                    // end so, where a drop is exact as above, drop the
                    // stores and compare them whole, as a process's end
                    // leaves them: what a drop writes out (a held log's
                    // commits) is held there. Elsewhere a cut answers what
                    // the device keeps, taken at the reopen where none was
                    // armed.
                    let dropped = power && !clean && exact && drop_ready;
                    assert!(
                        !dropped || !power_taken(),
                        "premise: a segment drawn to drop took no cut"
                    );
                    assert!(
                        !(power && power_owes_drop()) || (dropped && held_now),
                        "premise: a seed that owes a drop over commits held makes it here"
                    );
                    if power && !clean && !dropped {
                        note(Rec::Lost { step: STEP.get() });
                        // What was staged is lost, or, where it went into a
                        // shared table, kept as far as that was sealed.
                        land(&mut model.clone(), &mut staged);
                        note_event("power cut", &z, &r);
                        let (how, trail) = power_lay(z, r);
                        st.power[0] += 1;
                        st.power[1] += u64::from(how.starts_with("Tear"));
                        let why = format!("a power cut, {how}");
                        (z, r) = open_both(&cfg, (&dz, &dr), &why, &mut st)
                            .map_err(|e| format!("{e}\n  {}", trail.join("\n  ")))?;
                        let mut held = Vec::new();
                        for (name, d) in [("z", &z), ("r", &r)] {
                            let (got, faults) = scan_all(d);
                            if !faults.is_empty() {
                                return Err(format!(
                                    "{name} after a power cut, {how}: {}",
                                    faults.join("; ")
                                ));
                            }
                            match power_which(&got) {
                                Ok(k) => held.push(k),
                                Err((floor, n)) => {
                                    // The nearest state, by the keys that differ.
                                    let near = (floor..n)
                                        .min_by_key(|&k| {
                                            let want = live(&power_hist(k));
                                            got.keys()
                                                .chain(want.keys())
                                                .filter(|x| got.get(*x) != want.get(*x))
                                                .count()
                                        })
                                        .unwrap_or(floor);
                                    return Err(format!(
                                        "{name} after a power cut, {how}, holds none of the {} states from the one promised on (state {floor} of {n}); the nearest is state {near}: {}\n  {}",
                                        n - floor,
                                        model_diff(&got, &live(&power_hist(near))),
                                        trail.join("\n  ")
                                    ));
                                }
                            }
                        }
                        let k = held[0].max(held[1]);
                        st.power[2] += u64::from(k + 1 < power_len());
                        for (i, d) in [&mut z, &mut r].into_iter().enumerate() {
                            if held[i] < k {
                                bring(d, &power_hist(held[i]), &power_hist(k)).map_err(|e| {
                                    format!("bring a store to the other's state: {e}")
                                })?;
                            }
                        }
                        model = power_settle(k);
                        power_arm();
                    } else if clean {
                        land(&mut model, &mut staged);
                        note_commit("close", &z, &r);
                        z.close().map_err(|e| format!("close z: {e}"))?;
                        r.close().map_err(|e| format!("close r: {e}"))?;
                        power_promise(&model);
                        (z, r) = open_both(&cfg, (&dz, &dr), "a close", &mut st)?;
                    } else {
                        note(Rec::Lost { step: STEP.get() });
                        note_event("crash", &z, &r);
                        staged.clear();
                        st.power[3] += u64::from(dropped);
                        if dropped && held_now {
                            st.power[4] += 1;
                            power_dropped_held();
                        }
                        drop(z);
                        drop(r);
                        (z, r) = open_both(&cfg, (&dz, &dr), "a drop", &mut st)?;
                        if dropped {
                            power_arm();
                        }
                    }
                    let probe = all_probe(&pool, &absent);
                    let how = if clean { "a close" } else { "a crash" };
                    note_event(format!("reopen after {how}"), &z, &r);
                    check_keys(&format!("z, after {how}"), &z, &model, &probe, &mut fails);
                    check_keys(&format!("r, after {how}"), &r, &model, &probe, &mut fails);
                    // Under `ZFUZZ_KEYCHECK`, at a seed's first reopen that
                    // left a piece to the reads, the segment work's turns
                    // waited for, which verify every piece and return its
                    // segments to the plain mapping; the other reopens are
                    // left as the seed's own reads and turns leave them. A
                    // segment whose every piece the open itself read is
                    // left to nothing, and is not returned.
                    if keycheck_on() && st.routed == 0 && z.key_checks_routed() {
                        st.routed = 1;
                        if !cfg.bg {
                            // No thread takes a turn: a settle does it all.
                            z.settle().unwrap();
                        }
                        common::wait_for("the segments checked as they are read returned", || {
                            !z.key_checks_routed()
                        });
                    }
                }
                _ => {}
            }
        }
        // The cursor read on, dropped part way or at its end; or one made.
        // Not over a shared live table, which isolates no read from a write
        // made after it, nor in a seed whose stores share with a batch
        // staged, which a table shared when it was written holds as
        // committed.
        if let Some(c) = &mut beside.cursor {
            c.crossed += u64::from(commit_now);
            if beside.rng.chance(25) {
                let n = 1 + beside.rng.below(60);
                st.aside[0] += u64::from(c.crossed > 0);
                c.crossed = 0;
                if !c.read(n, &mut fails)? || beside.rng.chance(5) {
                    beside.cursor = None;
                }
            }
        } else if beside.rng.chance(4) && !z.live_shared() && (staged.is_empty() || !sharing) {
            if let Some(h) = claim(&z, &cfg)? {
                let from = match beside.rng.below(3) {
                    0 => Vec::new(),
                    1 => pool[beside.rng.below(pool.len())].clone(),
                    _ => absent[beside.rng.below(absent.len())].clone(),
                };
                let limit = [usize::MAX, 1 + beside.rng.below(200)][beside.rng.below(2)];
                beside.cursor = Some(Held::new(h, &from, limit, &model));
            }
        }
        // The handle that reads the staged batch, claimed and dropped.
        // Not in a seed whose `z` overwrites its puts, which a handle
        // stops.
        if !cfg.in_place && beside.rng.chance(2) {
            beside.dirty = match beside.dirty.take() {
                Some(_) => None,
                None => claim(&z, &cfg)?.inspect(|h| {
                    h.set_isolation(supdb::Isolation::Dirty);
                }),
            };
        }
        if !fails.is_empty() {
            break;
        }
        if scan_every && staged.is_empty() {
            let want = live(&model);
            for (name, d) in [("z", &z), ("r", &r)] {
                let (a, a_faults) = scan_all(d);
                if !a_faults.is_empty() || a != want {
                    let sources = first_diff_key(&a, &want)
                        .map(|k| format!("; {name}'s sources of the first: {}", d.debug_key(&k)))
                        .unwrap_or_default();
                    explain_scan(&format!("{name} scan"), d, &a, &want);
                    fail(
                        &mut fails,
                        format!(
                            "{name} scan differs from the model after step {step} (scanned every commit): {} {}{sources}",
                            model_diff(&a, &want),
                            a_faults.join("; ")
                        ),
                    );
                }
            }
        }
        if !fails.is_empty() {
            break;
        }
        // Full checks now and then, on a quiet store.
        if step % 200 == 199 {
            commit_both(&mut z, &mut r, &mut model, &mut staged)?;
            if rng.chance(75) {
                z.settle().map_err(|e| format!("settle z: {e}"))?;
                note_event("check, z settled", &z, &r);
            } else {
                note_event("check", &z, &r);
            }
            let probe = all_probe(&pool, &absent);
            check_keys("z writer", &z, &model, &probe, &mut fails);
            check_keys("r writer", &r, &model, &probe, &mut fails);
            if let Some(hz) = claim(&z, &cfg)? {
                check_keys("z fresh handle", &hz, &model, &probe, &mut fails);
            }
            for (i, h) in handles.iter().enumerate() {
                match &h.snap {
                    Some(snap) => check_keys(
                        &format!("handle {i} snapshot"),
                        &h.r,
                        snap,
                        &probe,
                        &mut fails,
                    ),
                    None => check_keys(&format!("handle {i}"), &h.r, &model, &probe, &mut fails),
                }
            }
            {
                let want = live(&model);
                let ((a, a_faults), (b, b_faults)) = (scan_all(&z), scan_all(&r));
                let tag = if cfg.cache { " (block cache on)" } else { "" };
                for x in &a_faults {
                    fail(&mut fails, format!("z {x}{tag}"));
                }
                for x in &b_faults {
                    fail(&mut fails, format!("r {x}{tag}"));
                }
                if a != want {
                    let sources = first_diff_key(&a, &want)
                        .map(|k| {
                            format!("; the writer's sources of the first: {}", z.debug_key(&k))
                        })
                        .unwrap_or_default();
                    explain_scan("z scan", &z, &a, &want);
                    fail(
                        &mut fails,
                        format!(
                            "z scan differs from the model{tag}: {}{sources}",
                            model_diff(&a, &want)
                        ),
                    );
                }
                if b != want {
                    let sources = first_diff_key(&b, &want)
                        .map(|k| format!("; the twin's sources of the first: {}", r.debug_key(&k)))
                        .unwrap_or_default();
                    explain_scan("r scan", &r, &b, &want);
                    fail(
                        &mut fails,
                        format!(
                            "r scan differs from the model{tag}: {}{sources}",
                            model_diff(&b, &want)
                        ),
                    );
                }
            }
            // And a page at a time, the page's size moving with the
            // check's turn and drawn from nothing, so that no seed's draws
            // move: a scan's limit counts the keys that hold a value,
            // wherever the deletes stand.
            let turn = step as usize / 200;
            let ends = &mut Ends {
                page: 1 + turn % 7,
                keys: &probe,
                rng: &mut beside.rng,
            };
            paged_check("z writer", &z, &model, ends, &mut st.paged, &mut fails);
            paged_check("r writer", &r, &model, ends, &mut st.paged, &mut fails);
            // One of the claimed handles, by the check's turn, at its
            // latest or at its snapshot.
            if let Some(h) = handles.get(turn % handles.len().max(1)) {
                let at = h.snap.as_ref().unwrap_or(&model);
                let name = match h.snap {
                    Some(_) => "a claimed handle's snapshot",
                    None => "a claimed handle",
                };
                scanned_against(name, &h.r, at, ends, &mut fails);
            }
            if let Some(hz) = claim(&z, &cfg)? {
                paged_check(
                    "z fresh handle",
                    &hz,
                    &model,
                    ends,
                    &mut st.paged,
                    &mut fails,
                );
            }
            // A checkpoint of `z` opened beside it, which a store under a
            // cipher does not make.
            if !under_cipher() && beside.rng.chance(15) {
                let root = common::scratch(&format!("{tag}-ck"));
                let ck = root.join("ck");
                z.checkpoint(&ck)
                    .map_err(|e| format!("a checkpoint of z: {e}"))?;
                note_event("checkpoint z", &z, &r);
                let c = Db::open(&ck, opts_z(&cfg))
                    .map_err(|e| format!("open a checkpoint of z: {e}"))?;
                check_keys("z's checkpoint", &c, &model, &probe, &mut fails);
                let ends = &mut Ends {
                    page: 1 + turn % 7,
                    keys: &probe,
                    rng: &mut beside.rng,
                };
                scanned_against("z's checkpoint", &c, &model, ends, &mut fails);
                drop(c);
                let _ = std::fs::remove_dir_all(&root);
                st.aside[3] += 1;
            }
        }
        if !fails.is_empty() {
            break;
        }
    }
    // Final: settle everything, and check through every path. A seed that
    // failed a check keeps the step it failed at.
    if fails.is_empty() {
        STEP.set(cfg.ops as i64);
        commit_both(&mut z, &mut r, &mut model, &mut staged)?;
        z.settle().map_err(|e| format!("settle z: {e}"))?;
        r.settle().map_err(|e| format!("settle r: {e}"))?;
        note_event("check, final, both settled", &z, &r);
        let probe = all_probe(&pool, &absent);
        check_keys("final z writer", &z, &model, &probe, &mut fails);
        check_keys("final r writer", &r, &model, &probe, &mut fails);
        if let Some(hz) = claim(&z, &cfg)? {
            check_keys("final z fresh handle", &hz, &model, &probe, &mut fails);
        }
        for (i, h) in handles.iter().enumerate() {
            match &h.snap {
                Some(snap) => check_keys(
                    &format!("final handle {i} snapshot"),
                    &h.r,
                    snap,
                    &probe,
                    &mut fails,
                ),
                None => check_keys(
                    &format!("final handle {i}"),
                    &h.r,
                    &model,
                    &probe,
                    &mut fails,
                ),
            }
        }
        if let Some(sn) = claim(&z, &cfg)? {
            sn.snapshot();
            check_keys("final z snapshot", &sn, &model, &probe, &mut fails);
            let ends = &mut Ends {
                page: 2,
                keys: &probe,
                rng: &mut beside.rng,
            };
            scanned_against("final z snapshot", &sn, &model, ends, &mut fails);
            for (i, h) in handles.iter().enumerate() {
                let at = h.snap.as_ref().unwrap_or(&model);
                scanned_against(&format!("final handle {i}"), &h.r, at, ends, &mut fails);
            }
        }
        for page in [1, 3] {
            let ends = &mut Ends {
                page,
                keys: &probe,
                rng: &mut beside.rng,
            };
            paged_check(
                "final z writer",
                &z,
                &model,
                ends,
                &mut st.paged,
                &mut fails,
            );
            paged_check(
                "final r writer",
                &r,
                &model,
                ends,
                &mut st.paged,
                &mut fails,
            );
        }
    }
    let mut ok = fails.is_empty();
    drop(handles);
    drop(writers);
    drop(beside);
    bank(&mut st, (&z, &dz), (&r, &dr));
    // A form file the store refused, took out of service or failed to
    // build answers nothing wrong -- the raw form answers in its place --
    // so the model cannot see it, and each is a defect of the form.
    if zpages_forced() && st.stride.failures > 0 && ok {
        fail(
            &mut fails,
            format!(
                "z's form files failed {} times: {}",
                st.stride.failures, st.stride
            ),
        );
        ok = false;
    }
    drop(z);
    drop(r);
    if ok {
        let _ = std::fs::remove_dir_all(&dz);
        let _ = std::fs::remove_dir_all(&dr);
        Ok(st)
    } else {
        Err(format!(
            "seed {seed} ({cfg:?}): {} failures, first: {:?}",
            fails.len(),
            &fails[..fails.len().min(4)]
        ))
    }
}

#[test]
fn fuzz_range() {
    run_range();
}

/// The range again with `z` kept under a cipher (`Encryption::Cipher`) and
/// `r` in the clear: the store whose files are in memory and whose
/// directory is sealed, read against the model and against a plain store
/// over the same writes, with each crash a store whose memory is gone.
#[test]
#[cfg(all(target_os = "linux", feature = "cipher"))]
fn fuzz_range_under_a_cipher() {
    CIPHER.set(true);
    run_range();
}

/// The range a third time, `z` under a cipher with a cache of sixteen
/// kilobytes: a store that does not fit what it may hold of itself, every
/// file of it read by the chunk, decrypted where it is read and given back
/// behind the read, against the model and a plain store. What holds a
/// store larger than its memory to the answers of one that fits.
#[test]
#[cfg(all(target_os = "linux", feature = "cipher"))]
fn fuzz_range_under_a_cipher_that_does_not_fit_its_cache() {
    CIPHER.set(true);
    CIPHER_CACHE.set(16 << 10);
    run_range();
}

/// The range a fourth time, `z` under a cipher with a cache of sixteen
/// kilobytes and the compact form forced on: every partition's form file
/// built from records read by the piece through that cache, sealed beside
/// its segment, and read and scanned through, against the model and a
/// plain store in the raw form over the same writes.
#[test]
#[cfg(all(target_os = "linux", feature = "cipher"))]
fn fuzz_range_under_a_cipher_with_the_compact_form() {
    CIPHER.set(true);
    CIPHER_CACHE.set(16 << 10);
    ZPAGES.set(true);
    run_range();
}

fn run_range() {
    known_switches();
    let from = env_u64("ZFUZZ_FROM").unwrap_or(0);
    let to = env_u64("ZFUZZ_TO").unwrap_or(from + DEFAULT_SEEDS);
    let want_cache = switch("ZFUZZ_CACHE").is_some();
    let verbose = env_flag("ZFUZZ_VERBOSE");
    let list = switch("ZFUZZ_SEEDS").and_then(|v| numbers(&v));
    let seeds: Vec<u64> = list.unwrap_or_else(|| (from..to).collect());
    assert!(!seeds.is_empty(), "no seed from {from} to {to}");
    if env_flag("ZFUZZ_STRIDE") {
        assert!(
            env_flag("ZFUZZ_ZPAGES"),
            "ZFUZZ_STRIDE forces the stride form on the store whose form is forced: set ZFUZZ_ZPAGES"
        );
    }
    let (mut bad, mut reopens, mut abandons, mut bindings, mut beside, mut switches) =
        (Vec::new(), 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut recuts = 0u64;
    let mut cuts = 0u64;
    let mut turns = 0u64;
    let mut point = [0u64; 18];
    let mut heads = [0u64; 2];
    let mut held = [0u64; 2];
    let mut reads = [0u64; 3];
    let mut frameless = 0u64;
    // Of those, the ones that own their tables: a seed that shares drops
    // no batch and fails no step, since a shared table stages nothing.
    let mut frameless_asked = 0u64;
    let mut held_due = 0u64;
    let (mut unpartitioned, mut owed, mut given) = (0u64, 0u64, 0u64);
    let mut in_place = [0u64; 2];
    // The seeds drawn to overwrite whose `z` did and shared a table.
    let mut placed_shared = 0u64;
    let mut share = [0u64; 7];
    let mut cond = [0u64; 7];
    let mut sharing_seeds = 0u64;
    // Of those, the seeds with the block cache on, the one place a scan
    // closes a shared table (`Reader::leave_idle`): a close returns the
    // store to its cache, and with none a scan merges whatever stands.
    let mut sharing_cached = 0u64;
    let mut stride = StrideStats::default();
    let mut paged = [0u64; 4];
    let mut rolled = [0u64; 5];
    let (mut seal_steps, mut seal_unreached, mut frameless_steps) = ([0u64; 4], [0u64; 4], 0u64);
    let mut slots_back = [0u64; 3];
    let mut power = [0u64; 5];
    let mut aside = [0u64; 8];
    let mut placed_drops = 0u64;
    let mut drops_copied = 0u64;
    let ran = seeds.len();
    let (mut evicted, mut fills, mut zreads) = (0u64, 0u64, 0u64);
    let mut one = 0u64;
    let mut lazy = 0u64;
    let (mut returned, mut routed) = (0u64, 0u64);
    let mut tailed = [0u64; 2];
    for seed in seeds {
        // The seeds whose held log builds no frames, from the draws alone.
        let drawn = seed_draws(seed, want_cache).0;
        if !drawn.held_frames {
            frameless += 1;
            frameless_asked += u64::from(!shares(&drawn));
        }
        if !drawn.flush_partitions {
            unpartitioned += 1;
        }
        if drawn.in_place {
            in_place[0] += 1;
        }
        if shares(&drawn) {
            sharing_seeds += 1;
            sharing_cached += u64::from(drawn.cache);
        }
        match run_seed(seed, want_cache, verbose) {
            Ok(s) => {
                if verbose && stride_on() {
                    eprintln!("seed {seed}: {}", s.stride);
                }
                stride.merge(&s.stride);
                reopens += s.reopens;
                abandons += s.abandons;
                cuts += s.cuts;
                turns += s.turns;
                bindings += s.bindings;
                beside += s.beside;
                owed += s.owed;
                given += s.given;
                evicted += s.evicted;
                fills += s.fills;
                one += s.one;
                lazy += s.lazy;
                returned += s.returned;
                routed += s.routed;
                tailed[0] += s.tailed[0];
                tailed[1] += s.tailed[1];
                zreads += s.zreads;
                switches += s.switches;
                recuts += s.recuts;
                in_place[1] += s.in_place;
                placed_shared += u64::from(drawn.in_place && s.in_place > 0 && s.z_shared > 0);
                for (a, b) in share.iter_mut().zip(s.share) {
                    *a += b;
                }
                for (a, b) in cond.iter_mut().zip(s.cond) {
                    *a += b;
                }
                for (a, b) in point.iter_mut().zip(s.point) {
                    *a += b;
                }
                heads[0] += s.heads[0];
                heads[1] += s.heads[1];
                held[0] += s.held[0];
                held[1] += s.held[1];
                for (a, b) in reads.iter_mut().zip(s.reads) {
                    *a += b;
                }
                for (a, b) in paged.iter_mut().zip(s.paged) {
                    *a += b;
                }
                for (a, b) in rolled.iter_mut().zip(s.rolled) {
                    *a += b;
                }
                for (a, b) in seal_steps.iter_mut().zip(s.seal_steps) {
                    *a += b;
                }
                for (a, b) in seal_unreached.iter_mut().zip(s.seal_steps_unreached) {
                    *a += b;
                }
                frameless_steps += s.seal_steps_frameless;
                for (a, b) in slots_back.iter_mut().zip(s.seal_slots_back) {
                    *a += b;
                }
                placed_drops += s.placed_drops;
                drops_copied += s.drops_copied;
                held_due += s.held_due;
                for (a, b) in aside.iter_mut().zip(s.aside) {
                    *a += b;
                }
                for (a, b) in power.iter_mut().zip(s.power) {
                    *a += b;
                }
            }
            Err(e) => bad.push(format!("seed {seed}: {e}")),
        }
    }
    eprintln!(
        "seeds {from}..{to}: reopens {reopens}, abandons {abandons}, merge cuts {cuts}, writers turned {turns}, bindings {bindings}, merges beside {beside}, cache units given back {evicted}, chunks decrypted {fills}, reads through a form {zreads}, forms-off switches {switches}, sparse forms recut {recuts}, heads owned {} given back {}, point parts {} admits {} key hits {} walk owned {} walk parts {} stale exits {} cursor steps {} bounds by head {} landings left {} quiet merges {} key sequences kept {} rank patches {} rank starts {} copies packed {} unpacked {}, seal pieces laid {}, log frames dropped {} spilled {}, held logs with no frames {frameless}, overwriting puts {} overwrites {}, point reads two-source {} layered {} placed {}, FAILURES {}",
        heads[0],
        heads[1],
        point[0],
        point[1],
        point[2],
        point[3],
        point[4],
        point[7],
        point[8],
        point[9],
        point[10],
        point[11],
        point[12],
        point[13],
        point[14],
        point[15],
        point[16],
        point[17],
        held[0],
        held[1],
        in_place[0],
        in_place[1],
        reads[0],
        reads[1],
        reads[2],
        bad.len()
    );
    eprintln!(
        "seeds {from}..{to}: paged walks {}, over a deleted key held unsealed {} in a piece {} in a partition under its delete {}",
        paged[0], paged[1], paged[2], paged[3]
    );
    eprintln!(
        "seeds {from}..{to}: flushes that do not partition {unpartitioned} seeds, drains that left a merge in flight owed {owed}, empty ranges given to a neighbour {given}"
    );
    if bad.is_empty() && ran >= 24 && given == 0 {
        bad.push(format!("no empty range went to a neighbour in {ran} seeds"));
    }
    eprintln!(
        "seeds {from}..{to}: cursors read past a commit {}, transactions committed {} aborted {}, checkpoints scanned {}, checks through a handle of the staged batch {}, runs of appends in one call {} of puts {}, reopens under other options {}",
        aside[0], aside[1], aside[2], aside[3], aside[4], aside[5], aside[6], aside[7]
    );
    // Each reached in a range of the gate's length: a store under a cipher
    // makes no checkpoint, and one whose handles all write shares its table,
    // over which no cursor is made. A seed with a stride of its own draws
    // its puts one at a time.
    let skipped = [
        share_mode() == 2,
        false,
        false,
        under_cipher(),
        false,
        false,
        env_flag("ZFUZZ_NOPUT") || env_flag("ZFUZZ_STRIDE"),
        false,
    ];
    if bad.is_empty() && ran >= GATE_SEEDS && aside.iter().zip(skipped).any(|(n, s)| *n == 0 && !s)
    {
        bad.push(format!(
            "no cursor, transaction, checkpoint, dirty handle, run of one call or reopen under other options of one kind in {ran} seeds: {aside:?}"
        ));
    }
    // With the block cache on and the options varied, a copy's block forms
    // beside the form files (`point_parts`), the point read's keys kept in
    // them and the cursor's steps through a file each stand and are read.
    // The steps are the stride form's, and only a range that forces it is
    // held to them.
    let forms = [point[0], point[2], point[8] + u64::from(!stride_on())];
    if bad.is_empty()
        && ran >= GATE_SEEDS
        && zpages_forced()
        && want_cache
        && env_flag("ZFUZZ_OPTVARY")
        && forms.contains(&0)
    {
        bad.push(format!(
            "no point part, key hit or cursor step of a form file in {ran} seeds: {forms:?}"
        ));
    }
    // A range that drew runs out of line and whose writers never went from
    // holding their blocks to holding their records tested no segment with
    // its blocks ahead of its key section.
    if bad.is_empty() && ran >= GATE_SEEDS && env_flag("ZFUZZ_OPTVARY") && turns == 0 {
        bad.push(format!(
            "no segment's writer turned to holding its records in {ran} seeds"
        ));
    }
    // A range that drew flushes that do not partition and never had one
    // find a merge in flight tested nothing of the owed drain.
    if bad.is_empty() && ran >= GATE_SEEDS && unpartitioned > 0 && owed == 0 {
        bad.push(format!(
            "{unpartitioned} seeds flushed without partitioning and no drain found a merge in flight"
        ));
    }
    // Asked to turn its heads copies on and off as it runs, a range that
    // made none, or gave none back, tested nothing of either.
    if bad.is_empty() && ran >= GATE_SEEDS && env_flag("ZFUZZ_HEADSFLIP") && heads.contains(&0) {
        bad.push(format!(
            "ZFUZZ_HEADSFLIP made no heads copy or gave none back in {ran} seeds: {heads:?}"
        ));
    }
    // The pages are held to the model wherever the deletes stand: a range
    // whose walks never met a deleted key's record in one of the places a
    // store keeps it tested nothing of that place.
    if bad.is_empty() && ran >= GATE_SEEDS && paged[0] > 0 && paged[1..].contains(&0) {
        bad.push(format!(
            "the paged walks met no deleted key in one of the places a store holds one: {paged:?}"
        ));
    }
    if power_on() {
        eprintln!(
            "seeds {from}..{to}: power cuts {}, laid torn {}, reopened short of the last commit {}, dropped with no cut {}, {} of them over commits held unwritten, {held_due} seeds owing one",
            power[0], power[1], power[2], power[3], power[4]
        );
        // A range of the gate's length that cut no power, laid no cut
        // torn, or lost no commit at one tested nothing of what a sync
        // does not cover; one that dropped no store with no cut held no
        // drop to writing out what it holds, and one with seeds whose held
        // log has frames that dropped none over commits held unwritten held
        // no drop to writing them out: such a seed's first reopen is one
        // (`Power::owes_drop`).
        let held_drops = power[4] >= held_due;
        // A drop is drawn only where a store's log has frames
        // (`Cfg::held_frames`), which `ZFUZZ_SHARE=all` turns off in every
        // seed: no drop can come there, and none is asked for.
        let drops = share_mode() == 2 || power[3] > 0;
        if bad.is_empty()
            && ran >= GATE_SEEDS
            && (power[1] == 0 || power[0] == power[1] || power[2] == 0 || !drops || !held_drops)
        {
            bad.push(format!(
                "the power cuts were none, all of one way, or lost nothing, in {ran} seeds: {power:?}"
            ));
        }
    }
    if env_flag("ZFUZZ_ROLLBACK") {
        eprintln!(
            "seeds {from}..{to}: batches dropped by a rollback {}, by a failed commit {}, by a refused write {}, out of a live table {}, by a run's failed write {}, with a write made in place {placed_drops}, of {} seeds that write so; {drops_copied} checkpoints with nothing in the live table but such a batch",
            rolled[0], rolled[1], rolled[2], rolled[3], rolled[4], in_place[0]
        );
        // Asked to drop batches, a range that never dropped one out of a
        // table, or never came one of the ways, tested nothing of it: under
        // a cipher too, whose log and runs are sealed. Nor a run's write,
        // nor one that dropped no write made in place, where seeds write so;
        // asked of two such seeds, since one may drop none.
        let placed = in_place[0] < 2 || placed_drops > 0;
        if bad.is_empty() && ran >= GATE_SEEDS && !(placed && !rolled.contains(&0)) {
            bad.push(format!(
                "ZFUZZ_ROLLBACK dropped no batch one of its ways, or none out of a table, or none written in place, in {ran} seeds: {rolled:?} {placed_drops} of {}",
                in_place[0]
            ));
        }
        // A cipher's store makes no checkpoint.
        if bad.is_empty() && ran >= GATE_SEEDS && drops_copied == 0 && !under_cipher() {
            bad.push(format!(
                "no checkpoint was made over a batch dropped where it lay, in {ran} seeds"
            ));
        }
        let steps: Vec<String> = SEAL_STEPS
            .iter()
            .zip(seal_steps.iter().zip(seal_unreached))
            .map(|(k, (n, u))| format!("{} {n} (unreached {u})", k.step))
            .collect();
        eprintln!(
            "seeds {from}..{to}: steps of the segment work failed and answered: {}; a seal's in a seed with no frames, taken back to the flush ahead: {frameless_steps}, asked of {frameless_asked} seeds; a slot's in a seed with no frames, of another publish than the batch's seal in neither store, one, both: {slots_back:?}",
            steps.join(", ")
        );
        // Each kind failed and answered, in a range of the gate's length.
        // And a seal's, in every seed whose held log builds no frames and
        // that shares no table.
        let frameless_due = frameless_steps < frameless_asked;
        if bad.is_empty() && ran >= GATE_SEEDS && (seal_steps.contains(&0) || frameless_due) {
            bad.push(format!(
                "ZFUZZ_ROLLBACK failed no step of the segment work of a kind in {ran} seeds, or none of a seal in one of the {frameless_asked} seeds with no frames asked for one ({frameless_steps}): {}",
                steps.join(", ")
            ));
        }
    }
    eprintln!(
        "seeds {from}..{to}: partitions with a fence past a word {}, under a shorter name in the directory {}",
        tailed[0], tailed[1]
    );
    // A long range draws keys that agree past sixteen bytes in many of
    // its seeds: one that cut between none of them tested nothing of a
    // fence past a word, and one that gave no directory a name it could
    // not hold whole nothing of the short names -- but under the stride
    // form's steer, whose seeds draw keys of one width of the steer's own
    // and none long enough for such a name.
    if bad.is_empty()
        && ran >= 100
        && switch("ZFUZZ_SHAPES").is_none()
        && (tailed[0] == 0 || (tailed[1] == 0 && !stride_on()))
    {
        bad.push(format!(
            "no partition was fenced past a word, or none named past a directory's length, in {ran} seeds: {tailed:?}"
        ));
    }
    if share_mode() > 0 {
        eprintln!(
            "seeds {from}..{to}: {sharing_seeds} sharing, {placed_shared} that overwrote puts too, shared tables installed {} left at a commit {} left at a seal {}, writes through handles {}, closed by scans {} settled {}, closed beside idle handles {}",
            share[0], share[1], share[2], share[3], share[4], share[5], share[6]
        );
        // Asked to share, a range whose stores never went to the shared
        // table and back tested nothing of it, nor one whose seeds with
        // the block cache never had a table closed by their scans, or none
        // closed beside handles alive and idle.
        if ran >= GATE_SEEDS
            && sharing_seeds > 0
            && (share[0] == 0
                || share[1] + share[2] == 0
                || share[3] == 0
                || (sharing_cached > 0 && share[4..].contains(&0)))
        {
            bad.push(format!(
                "ZFUZZ_SHARE reached no flip in {sharing_seeds} sharing seeds: {share:?}"
            ));
        }
        // Nor one that drew a store to overwrite its puts, where every seed
        // shares, and had none both overwrite and share.
        if ran >= GATE_SEEDS && share_mode() == 2 && in_place[0] > 0 && placed_shared == 0 {
            bad.push(format!(
                "no store both overwrote a put and shared its table, in {ran} seeds: {in_place:?}"
            ));
        }
        eprintln!(
            "seeds {from}..{to}: conditional writes applied and refused by the writer {} {}, in a transaction {} {}, through a handle {} {}, read-modify-writes {}",
            cond[0], cond[1], cond[2], cond[3], cond[4], cond[5], cond[6]
        );
        // And a range whose conditional writes never took one of their
        // paths, or never met a condition that applies or one that refuses
        // on it, tested nothing of that.
        if ran >= GATE_SEEDS && sharing_seeds > 0 && cond.contains(&0) {
            bad.push(format!(
                "ZFUZZ_SHARE made no conditional write on one of its paths in {sharing_seeds} sharing seeds: {cond:?}"
            ));
        }
    }
    if stride_on() {
        // Summed over the seeds, the files as each seed's most at once.
        eprintln!("seeds {from}..{to}: {stride}");
        // A steer that reaches no partition passes every check over the
        // block form alone, so a range in which no stride file answered a
        // read is a run that did not test what it was asked to.
        if stride.reads == 0 && ran >= GATE_SEEDS {
            bad.push(format!(
                "the stride form served no read in {ran} seeds: the steer reached no partition ({stride})"
            ));
        }
        // Asked for the sparse form, a range that built none read no key
        // by a search of its numbers.
        if sparse_on() && stride.sparse == 0 && ran >= GATE_SEEDS {
            bad.push(format!(
                "no sparse stride file was built in {ran} seeds: the steer made no run with gaps ({stride})"
            ));
        }
        // And asked to move its partitions between the forms, a range in
        // which none left the stride form moved nothing.
        if convert_on() && stride.converts_back == 0 && ran >= GATE_SEEDS {
            bad.push(format!(
                "no partition left the stride form in {ran} seeds: the asks reached none ({stride})"
            ));
        }
    }
    for b in &bad {
        eprintln!("FAIL: {b}");
    }
    assert!(bad.is_empty(), "{} seeds failed", bad.len());
    // A run under a cache too small for its stores is a run of nothing
    // unless the cache turned over: every chunk read was decrypted for the
    // read and given back behind it, many times over.
    let some = ran >= DEFAULT_SEEDS as usize;
    if some && under_cipher() && cipher_cache().is_some_and(|b| b < 1 << 20) {
        assert!(
            evicted > 0 && fills > 0,
            "a small cache gave nothing back: {evicted} units, {fills} chunks"
        );
    }
    // And a run with the compact form forced is a run of the raw form
    // unless reads were answered through form files.
    if some && zpages_forced() {
        assert!(zreads > 0, "no read or scan went through a form file");
    }
    // And a run under `ZFUZZ_ONEFILE` is a run of two stores of files
    // unless `z` kept files in its data file: its segments, or under
    // `ZFUZZ_CIPHER` their envelopes.
    if some && one_file_on() {
        assert!(one > 0, "no store kept a file in its data file");
    }
    // And one under `ZFUZZ_KEYCHECK` read through no segment whose checks
    // its open left to its reads unless a reopen left some -- in the clear:
    // a store under a cipher reads envelopes whose tags it checks, and
    // leaves no section's checks to its reads (`Bytes::authenticated`).
    if keycheck_on() && ran > 0 {
        eprintln!(
            "seeds {from}..{to}: segments checked as they are read at the reopens {lazy}, returned to the plain mapping {returned}, seeds with a piece left {routed}"
        );
        if under_cipher() {
            assert_eq!(
                lazy, 0,
                "a store under a cipher left a section's checks to its reads"
            );
        } else {
            assert!(
                ran < GATE_SEEDS || lazy > 0,
                "no reopen left a segment's checks to its reads"
            );
            assert!(
                returned >= routed,
                "{routed} seeds waited for a return to the plain mapping and {returned} came"
            );
            // A section has pieces past the ones its open reads only where it
            // is longer than they are, which few of a seed's segments are.
            assert!(
                ran < 200 || routed > 0,
                "no reopen left a piece of a segment to its reads"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Concurrency: readers on threads against a writer that appends, commits,
// seals, flushes and settles while merges and promotions land.

fn pack(epoch: u32, n: u32) -> u64 {
    ((epoch as u64) << 32) | n as u64
}

fn cvalue(epoch: u32, i: u32, pad: usize) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&epoch.to_le_bytes());
    v.extend_from_slice(&i.to_le_bytes());
    v.extend(std::iter::repeat_n(b'.', pad));
    v
}

fn parse_c(v: &[u8]) -> (u32, u32) {
    (
        u32::from_le_bytes(v[0..4].try_into().unwrap()),
        u32::from_le_bytes(v[4..8].try_into().unwrap()),
    )
}

/// A concurrent seed's store, run with its readers on threads: `Ok` with the
/// point reads its stride files answered.
fn run_concurrent(seed: u64, secs_ops: usize) -> Result<(u64, u64), String> {
    let mut rng = Rng::new(seed ^ 0xC0FFEE);
    let cfg = pick_cfg(&mut rng, false);
    let dir = common::scratch(&format!("c{seed}"));
    let heads_flip = env_flag("ZFUZZ_HEADSFLIP") && env_flag("ZFUZZ_ZPAGES");
    let convert = convert_on();
    // Under `ZFUZZ_STRIDE` the store forced with the stride form under it,
    // and the writes shaped so that every partition qualifies: one run of
    // numbers at one width, every key written before the readers start, and
    // a key's later writes puts of one value of one width -- the value its
    // count of puts -- with no delete, which would leave a hole.
    let stride = stride_on();
    let made = if heads_flip || stride {
        opts_z(&cfg)
    } else {
        opts(&cfg)
    };
    let made = Options {
        one_file: one_file_on(),
        ..made
    };
    let mut db = Db::create(&dir, with_cipher(made)).map_err(|e| format!("create: {e}"))?;
    census_gate(&db, heads_flip || stride);
    let nkeys = 150 + rng.below(250);
    let keys: Arc<Vec<Vec<u8>>> = Arc::new(
        (0..nkeys)
            .map(|i| {
                if stride {
                    format!("c{i:05}").into_bytes()
                } else if i % 7 == 0 {
                    format!("c{:03}-long-key-{}", i, "x".repeat(i % 20)).into_bytes()
                } else {
                    format!("c{:05}", i * 3).into_bytes()
                }
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
    );
    // Per key: the (epoch, n) the writer has committed, and has begun to
    // commit, written ahead of the call that commits it: a handle at its
    // latest sees nothing the writer has only staged. Under the stride form
    // n is how many times the key was put.
    let committed: Arc<Vec<AtomicU64>> =
        Arc::new((0..keys.len()).map(|_| AtomicU64::new(0)).collect());
    let begun: Arc<Vec<AtomicU64>> = Arc::new((0..keys.len()).map(|_| AtomicU64::new(0)).collect());
    let mut epoch = vec![0u32; keys.len()];
    let mut n = vec![0u32; keys.len()];
    if stride {
        for (i, k) in keys.iter().enumerate() {
            n[i] = 1;
            db.put(k, &cvalue(0, 1, STRIDE_PAD));
        }
        db.commit().map_err(|e| format!("commit: {e}"))?;
        db.flush().map_err(|e| format!("flush: {e}"))?;
        db.zpages_settle()
            .map_err(|e| format!("zpages settle: {e}"))?;
        for i in 0..keys.len() {
            committed[i].store(pack(0, 1), Ordering::SeqCst);
            begun[i].store(pack(0, 1), Ordering::SeqCst);
        }
    }
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let errs: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let reads_done = Arc::new(AtomicU64::new(0));
    let beside = Arc::new(common::beside::Beside::new(3));
    let mut threads = Vec::new();
    for t in 0..3u64 {
        let h = db.reader().map_err(|e| format!("reader: {e}"))?;
        let (keys, committed, begun, stop, errs, reads_done) = (
            keys.clone(),
            committed.clone(),
            begun.clone(),
            stop.clone(),
            errs.clone(),
            reads_done.clone(),
        );
        let beside = beside.clone();
        threads.push(std::thread::spawn(move || {
            let _reading = beside.reader(t as usize, &stop);
            let mut rng = Rng::new(seed * 31 + t);
            let mut last = vec![0u64; keys.len()];
            let mut turn = 0u64;
            while !stop.load(Ordering::Relaxed) {
                // Under `ZFUZZ_HEADSFLIP` a short scan every few reads: a
                // scan's start seeks its partition's ordered index, whose
                // heads the flips copy and give back beside it, and the
                // store's scans are what the copies wait for. Held to
                // order alone, the values being the writer's to move.
                turn += 1;
                if heads_flip && turn.is_multiple_of(8) {
                    let from = &keys[(turn as usize / 8) % keys.len()];
                    let mut prev: Option<Vec<u8>> = None;
                    let mut bad = None;
                    let done = h.scan(from, 8, |k, _| {
                        if k < from.as_slice() || prev.as_deref().is_some_and(|p| p > k) {
                            bad = Some(k.to_vec());
                        }
                        prev = Some(k.to_vec());
                    });
                    if let Err(e) = done {
                        errs.lock().unwrap().push(format!("thread {t}: scan: {e}"));
                        return;
                    }
                    if let Some(k) = bad {
                        errs.lock().unwrap().push(format!(
                            "thread {t}: a scan from {} out of order at {}",
                            show(from),
                            show(&k)
                        ));
                        return;
                    }
                }
                let i = rng.below(keys.len());
                let lo = committed[i].load(Ordering::SeqCst);
                let mut vals = Vec::new();
                let res = h.read_all(&keys[i], |v| vals.push(v.to_vec()));
                let cnt = h.count(&keys[i]);
                let hi = begun[i].load(Ordering::SeqCst);
                // The count and the read are two operations and the key may
                // move between them, so the count is not held to the read.
                let n_read = match (res, cnt) {
                    (Ok(n), Ok(_)) => n,
                    (a, b) => {
                        errs.lock().unwrap().push(format!("thread {t}: read errors {a:?} {b:?}"));
                        return;
                    }
                };
                if n_read as usize != vals.len() {
                    errs.lock().unwrap().push(format!("thread {t}: n {n_read} != {}", vals.len()));
                    return;
                }
                // The values: one epoch, indexes 0..n, in order; under the
                // stride form one value, whose index is the key's count of
                // puts.
                let mut epoch = None;
                if stride && vals.len() > 1 {
                    errs.lock().unwrap().push(format!(
                        "thread {t}: key {}: {} values of a key only ever put",
                        show(&keys[i]),
                        vals.len()
                    ));
                    return;
                }
                for (j, v) in vals.iter().enumerate() {
                    if v.len() < 8 {
                        errs.lock().unwrap().push(format!("thread {t}: short value"));
                        return;
                    }
                    let (e, idx) = parse_c(v);
                    if epoch.is_some_and(|x| x != e) || (!stride && idx as usize != j) {
                        errs.lock().unwrap().push(format!(
                            "thread {t}: key {}: values out of shape at {j}: epoch {e} idx {idx} (first epoch {epoch:?})",
                            show(&keys[i])
                        ));
                        return;
                    }
                    epoch = Some(e);
                }
                let got = match vals.first() {
                    None => None,
                    Some(v) if stride => Some(pack(epoch.unwrap(), parse_c(v).1)),
                    Some(_) => Some(pack(epoch.unwrap(), vals.len() as u32)),
                };
                // Monotone and bounded: what was committed before the read
                // started is a floor, what a commit had begun on by its end a ceiling.
                match got {
                    Some(g) => {
                        if g < lo {
                            errs.lock().unwrap().push(format!(
                                "thread {t}: key {}: read {:?} below the committed floor {:?}",
                                show(&keys[i]),
                                (g >> 32, g & 0xffff_ffff),
                                (lo >> 32, lo & 0xffff_ffff)
                            ));
                            return;
                        }
                        if g > hi {
                            errs.lock().unwrap().push(format!(
                                "thread {t}: key {}: read {:?} above the ceiling {:?} of the commits begun",
                                show(&keys[i]),
                                (g >> 32, g & 0xffff_ffff),
                                (hi >> 32, hi & 0xffff_ffff)
                            ));
                            return;
                        }
                        if g < last[i] {
                            errs.lock().unwrap().push(format!(
                                "thread {t}: key {}: went backwards {:?} -> {:?}",
                                show(&keys[i]),
                                (last[i] >> 32, last[i] & 0xffff_ffff),
                                (g >> 32, g & 0xffff_ffff)
                            ));
                            return;
                        }
                        last[i] = g;
                    }
                    None => {
                        // Nothing read: nothing was committed, or the key
                        // was reset since. A floor with n > 0 at the same
                        // epoch is a lost key.
                        if (lo & 0xffff_ffff) > 0 && (hi >> 32) == (lo >> 32) {
                            // The key may have been deleted at a later epoch
                            // (committed floor is (epoch, n) of the latest
                            // commit, which after a delete is (epoch, 0)).
                            errs.lock().unwrap().push(format!(
                                "thread {t}: key {}: read nothing under a committed floor {:?}",
                                show(&keys[i]),
                                (lo >> 32, lo & 0xffff_ffff)
                            ));
                            return;
                        }
                    }
                }
                reads_done.fetch_add(1, Ordering::Relaxed);
                beside.read(t as usize, turn);
            }
        }));
    }
    // The writer.
    let mut staged: Vec<usize> = Vec::new();
    // Ahead of every call that commits what is staged.
    let begin = |staged: &[usize], epoch: &[u32], n: &[u32]| {
        for &j in staged {
            begun[j].store(pack(epoch[j], n[j]), Ordering::SeqCst);
        }
    };
    for step in 0..secs_ops {
        if heads_flip && step.is_multiple_of(61) {
            db.zgate_set(if (step / 61) % 2 == 0 { 1 } else { 2 });
        }
        if convert && step.is_multiple_of(53) {
            db.zpages_convert_ask(step / 53);
        }
        let i = rng.below(keys.len());
        if stride {
            n[i] += 1;
            db.put(&keys[i], &cvalue(epoch[i], n[i], STRIDE_PAD));
        } else if rng.chance(4) {
            db.delete(&keys[i]);
            epoch[i] += 1;
            n[i] = 0;
        } else {
            let pad = rng.below(60);
            db.append(&keys[i], &cvalue(epoch[i], n[i], pad));
            n[i] += 1;
        }
        staged.push(i);
        if rng.chance(8) {
            begin(&staged, &epoch, &n);
            db.commit().map_err(|e| format!("commit: {e}"))?;
            for &j in &staged {
                committed[j].store(pack(epoch[j], n[j]), Ordering::SeqCst);
            }
            staged.clear();
        }
        match rng.below(400) {
            0..=3 => {
                begin(&staged, &epoch, &n);
                db.commit().map_err(|e| format!("commit: {e}"))?;
                for &j in &staged {
                    committed[j].store(pack(epoch[j], n[j]), Ordering::SeqCst);
                }
                staged.clear();
                db.seal().map_err(|e| format!("seal: {e}"))?;
            }
            4..=5 => {
                begin(&staged, &epoch, &n);
                db.commit().map_err(|e| format!("commit: {e}"))?;
                for &j in &staged {
                    committed[j].store(pack(epoch[j], n[j]), Ordering::SeqCst);
                }
                staged.clear();
                db.flush().map_err(|e| format!("flush: {e}"))?;
            }
            6..=14 => db.settle().map_err(|e| format!("settle: {e}"))?,
            15..=18 => {
                db.settle().map_err(|e| format!("settle: {e}"))?;
                // With the segment work inline nothing but a settle of the
                // form starts a form file's build or takes a request for a
                // conversion (`Db::zpages_settle`): on a thread of its own
                // the segment work does both at the turns of its loop
                // (`Maint::z_step`). So under `ZFUZZ_STRIDE` an inline
                // seed settles the form here, beside the readers, as the
                // sequential range's does; without it such a seed's
                // partitions had no stride file until the settled asks at
                // its end, every request above was replaced untaken, and
                // its readers read no form a build or a conversion had
                // just swapped in.
                if stride && !cfg.bg {
                    db.zpages_settle()
                        .map_err(|e| format!("zpages settle: {e}"))?;
                }
            }
            _ => {}
        }
        if step % 64 == 0 {
            // Every stretch of the writes with reads of every reader's
            // after it, whatever the machine gives their threads.
            beside.through();
            if !errs.lock().unwrap().is_empty() {
                break;
            }
        }
    }
    begin(&staged, &epoch, &n);
    db.commit().map_err(|e| format!("commit: {e}"))?;
    for &j in &staged {
        committed[j].store(pack(epoch[j], n[j]), Ordering::SeqCst);
    }
    db.settle().map_err(|e| format!("settle: {e}"))?;
    if convert {
        // The asks above are taken at the segment work's turn with the
        // builder free and nothing due it, each one replaced by the next:
        // beside the seals' and merges' builds a seed's asks were all
        // replaced untaken in one run of the stride group, and the range's
        // check that a partition left the stride form went red over a
        // store that was never asked. With the readers still at it, the
        // first served partition is asked three times and each ask settled,
        // which takes it, so it moves to the form it is not in three times
        // over: a stride file to the block form, and a block file back --
        // the keys here are numbers of one width, which a block file's move
        // into the stride form asks of them (`StrideNo::askable`). Out,
        // in, out, or in, out, in where the asks above left it a block
        // file: a move each way at the least. (Asked by turns until one
        // left, the served partitions were asked once in every run, the
        // first a stride file each time, so the turns and their bound were
        // reached by nothing.)
        //
        // The count starts with the builder at rest. A plain settle joins
        // no form build and takes no ask, so with the builder free at the
        // loop's end and its last ask not yet taken, the segment work's
        // turn behind the settle above started that conversion, it landed
        // inside the first settled ask, and three asks read as four moves
        // -- (1, 3), once in a gate's stride group and in every run with
        // that state built. The form's own settle takes what was asked and
        // waits for it.
        db.zpages_settle()
            .map_err(|e| format!("zpages settle: {e}"))?;
        let before = db.zpage_counts();
        for _ in 0..3 {
            db.zpages_convert_ask(0);
            db.zpages_settle()
                .map_err(|e| format!("zpages settle: {e}"))?;
        }
        let after = db.zpage_counts();
        let moved = (
            after.stride_converts - before.stride_converts,
            after.stride_converts_back - before.stride_converts_back,
        );
        if moved.0 + moved.1 != 3 || moved.0.abs_diff(moved.1) != 1 {
            return Err(format!(
                "seed {seed} ({cfg:?}): three settled asks of the first partition moved it in and out {moved:?} times; \
                 of the asks the segment work took, {} found no served partition free and {} one that may not move",
                after.convert_ask_unserved - before.convert_ask_unserved,
                after.convert_ask_unmoved - before.convert_ask_unmoved,
            ));
        }
    }
    stop.store(true, Ordering::Relaxed);
    for t in threads {
        t.join().map_err(|_| "reader thread panicked".to_string())?;
    }
    let e = errs.lock().unwrap().clone();
    if !e.is_empty() {
        return Err(format!("seed {seed} ({cfg:?}): {:?}", &e[..e.len().min(4)]));
    }
    // Under `ZFUZZ_ONEFILE` a seed whose store kept nothing in its data
    // file ran a store of files.
    if one_file_on() && db.stats().one.is_none_or(|c| c.files == 0) {
        return Err(format!(
            "seed {seed} ({cfg:?}): the store kept no file in its data file: {:?}",
            db.stats().one
        ));
    }
    if reads_done.load(Ordering::Relaxed) == 0 {
        return Err(format!("seed {seed} ({cfg:?}): the readers read nothing"));
    }
    let (owned, given, _) = db.heads_owned_counts();
    let c = db.zpage_counts();
    if stride && (c.fallbacks, c.damaged, c.build_failed) != (0, 0, 0) {
        return Err(format!(
            "seed {seed} ({cfg:?}): the form files failed: {c:?}"
        ));
    }
    eprintln!(
        "concurrent seed {seed}: reads {}, heads owned {owned} given back {given}, stride files {} builds {} reads {}, moved in {} out {}",
        reads_done.load(Ordering::Relaxed),
        c.stride_files,
        c.stride_builds,
        c.stride_reads,
        c.stride_converts,
        c.stride_converts_back
    );
    let _ = std::fs::remove_dir_all(&dir);
    Ok((c.stride_reads, c.stride_converts_back))
}

/// The padding of a concurrent seed's values under the stride form: one
/// width for every value, the epoch and the count before it.
const STRIDE_PAD: usize = 8;

#[test]
fn concurrent_range() {
    known_switches();
    let from = env_u64("ZFUZZ_FROM").unwrap_or(0);
    let to = env_u64("ZFUZZ_TO").unwrap_or(from + 3);
    assert!(from < to, "no seed from {from} to {to}");
    let ops = env_u64("ZFUZZ_OPS").unwrap_or(4000) as usize;
    if env_flag("ZFUZZ_STRIDE") {
        assert!(
            env_flag("ZFUZZ_ZPAGES"),
            "ZFUZZ_STRIDE forces the stride form on the store whose form is forced: set ZFUZZ_ZPAGES"
        );
    }
    let mut bad = Vec::new();
    let (mut stride_reads, mut moved_out) = (0u64, 0u64);
    for seed in from..to {
        let heard = common::panics::seen();
        match std::panic::catch_unwind(|| run_concurrent(seed, ops)) {
            Ok(Ok(_)) if common::panics::seen() != heard => {
                bad.push(format!("seed {seed}: a thread of the store's panicked"))
            }
            Ok(Ok((reads, out))) => {
                stride_reads += reads;
                moved_out += out;
            }
            Ok(Err(e)) => bad.push(e),
            Err(p) => bad.push(format!("seed {seed}: PANIC {}", panic_text(p.as_ref()))),
        }
    }
    // As the sequential range's: a run whose stride files answered nothing
    // passed over the block form alone and tested nothing it was asked to.
    if stride_on() && stride_reads == 0 && to > from {
        bad.push(format!(
            "the stride form served no read in seeds {from}..{to}"
        ));
    }
    if convert_on() && moved_out == 0 && to > from {
        bad.push(format!(
            "no partition left the stride form in seeds {from}..{to}"
        ));
    }
    for b in &bad {
        eprintln!("FAIL: {b}");
    }
    assert!(bad.is_empty(), "{} seeds failed", bad.len());
}

// -- a flush answered early ---------------------------------------------------

/// The small stores an early seed makes, one after another.
const EARLY_STORES: usize = 8;

/// What an early seed's stores came to. `due` flushes are those the policy
/// and the load let be answered ahead of their segments' syncs: `shuffled` of
/// them over a load in no order, `policies` of them under `Always`,
/// `EveryN` and `Explicit`, `held` of them with the segments' syncs kept
/// from the device past the flush's answer, and `copied` of those until the
/// segments had been read from memory.
#[derive(Clone, Copy, Debug, Default)]
struct Early {
    due: u64,
    shuffled: u64,
    policies: [u64; 3],
    held: u64,
    copied: u64,
    drains_early: u64,
    landings_copied: u64,
    copies_back: u64,
    /// The stores ended by a close, a crash and a copy of the directory, and
    /// the directories laid as a power cut left them.
    ends: [u64; 4],
}

impl Early {
    fn add(&mut self, o: &Early) {
        self.due += o.due;
        self.shuffled += o.shuffled;
        self.held += o.held;
        self.copied += o.copied;
        self.drains_early += o.drains_early;
        self.landings_copied += o.landings_copied;
        self.copies_back += o.copies_back;
        for (a, b) in self.ends.iter_mut().zip(o.ends) {
            *a += b;
        }
        for (a, b) in self.policies.iter_mut().zip(o.policies) {
            *a += b;
        }
    }
}

/// The states the committed store has been in, for the threads that read
/// beside the writer: each is put here ahead of its commit and `done` counts
/// it behind, so a read begun with `done` at n and ended with m states here is
/// of one of the states n to m.
struct Shown {
    states: std::sync::Mutex<Vec<Arc<Model>>>,
    done: std::sync::atomic::AtomicUsize,
}

impl Shown {
    fn since(&self, from: usize) -> Vec<Arc<Model>> {
        self.states.lock().unwrap()[from..].to_vec()
    }

    fn done(&self) -> usize {
        self.done.load(Ordering::SeqCst)
    }
}

/// A hold the seal's syncs wait at until it is lifted (`Reading`), or until
/// the bound of every wait here has gone (`common::WAIT`): a flush that waits
/// for the syncs it was due to leave behind is a failure then and no hang.
#[derive(Default)]
struct Hold {
    lifted: std::sync::Mutex<bool>,
    told: std::sync::Condvar,
    outwaited: std::sync::atomic::AtomicBool,
}

impl Hold {
    fn lift(&self) {
        *self.lifted.lock().unwrap() = true;
        self.told.notify_all();
    }

    #[cfg(target_os = "linux")]
    fn wait(&self) {
        let l = self.lifted.lock().unwrap();
        let wait = self.told.wait_timeout_while(l, common::WAIT, |l| !*l);
        if wait.unwrap().1.timed_out() {
            self.outwaited.store(true, Ordering::SeqCst);
        }
    }
}

/// The hold on a seal's syncs, and the threads that read beside it. Dropped
/// however the store ends: the hold lifted, then the threads joined.
struct Reading {
    hold: Arc<Hold>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    /// The threads' reads, and the count of them that lifts the hold.
    reads: Arc<AtomicU64>,
    go_at: Arc<AtomicU64>,
    threads: Vec<std::thread::JoinHandle<Vec<String>>>,
}

impl Reading {
    fn end(&mut self) -> Vec<String> {
        self.stop.store(true, Ordering::SeqCst);
        self.hold.lift();
        let mut bad = Vec::new();
        for t in std::mem::take(&mut self.threads) {
            match t.join() {
                Ok(b) => bad.extend(b),
                Err(p) => bad.push(format!("a reader panicked: {}", panic_text(p.as_ref()))),
            }
        }
        bad
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

/// One read of `r`, drawn, held to the states it may be of: a point read, a
/// count, or a scan or a cursor from any key.
fn early_read(r: &Reader, keys: &[Vec<u8>], shown: &Shown, rng: &mut Rng) -> Result<(), String> {
    let k = &keys[rng.below(keys.len())];
    let from = shown.done();
    let limit = [3, 1 + rng.below(40), usize::MAX][rng.below(3)];
    let what = rng.below(12);
    let mut got = Model::new();
    let mut counted = None;
    match what {
        0..=7 => {
            let vs = read_vec(r, k)?;
            if !vs.is_empty() {
                got.insert(k.clone(), vs);
            }
        }
        8 => counted = Some(r.count(k).map_err(|e| format!("a count: {e}"))?),
        9 | 10 => {
            let f = &mut |k: &[u8], v: &[u8]| {
                got.entry(k.to_vec()).or_default().push(v.to_vec());
            };
            r.scan(k, limit, common::kv(f))
                .map_err(|e| format!("a scan: {e}"))?;
        }
        _ => {
            let mut c = r.cursor(k, limit);
            while let Some((k, v)) = c.next_value().map_err(|e| format!("a cursor: {e}"))? {
                got.entry(k.to_vec()).or_default().push(v.to_vec());
            }
        }
    }
    let of = |m: &Model| -> Model {
        let live = m.range(k.clone()..).filter(|(_, v)| !v.is_empty());
        let n = if what <= 7 { 1 } else { limit };
        live.take(n)
            .filter(|(g, _)| what > 7 || *g == k)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    let may = shown.since(from);
    let right = may.iter().any(|m| match counted {
        Some(n) => n == m.get(k).map_or(0, |v| v.len() as u64),
        None => of(m) == got,
    });
    if right {
        return Ok(());
    }
    let what = match what {
        0..=7 => "a point read",
        8 => "a count",
        9 | 10 => "a scan",
        _ => "a cursor",
    };
    let why = match counted {
        Some(n) => format!("{n} counted"),
        None => model_diff(&got, &of(&may[0])),
    };
    Err(format!(
        "{what} from {} for {limit} keys, of none of the {} states it may be of: {why}",
        show(k),
        may.len()
    ))
}

/// `ops` written to `db` and committed, as a transaction or a batch, and
/// shown to the threads.
fn early_commit(
    db: &mut Db,
    ops: &[Op],
    model: &mut Model,
    shown: &Shown,
    rng: &mut Rng,
) -> Result<(), String> {
    let puts = ops.iter().any(|o| matches!(o, Op::Put(..)));
    for op in ops {
        apply(model, op);
        note(Rec::Write {
            step: STEP.get(),
            op: op.clone(),
        });
    }
    let next = Arc::new(model.clone());
    shown.states.lock().unwrap().push(next);
    if !puts && rng.chance(30) {
        let mut t = db.begin();
        for op in ops {
            match op {
                Op::Append(k, v) => t.append(k, v),
                Op::Delete(k) => t.delete(k),
                Op::Put(..) => unreachable!("no puts here"),
            }
        }
        t.commit().map_err(|e| format!("a transaction: {e}"))?;
    } else {
        for op in ops {
            make(op, db);
        }
        db.commit().map_err(|e| format!("a commit: {e}"))?;
    }
    shown.done.fetch_add(1, Ordering::SeqCst);
    note_commit("commit", db, db);
    Ok(())
}

/// Writes of any kind over any key of `keys`, `most` at the most.
fn early_ops(rng: &mut Rng, keys: &[Vec<u8>], most: usize, big: bool) -> Vec<Op> {
    let mut ops = Vec::new();
    for _ in 0..1 + rng.below(most) {
        let k = keys[rng.below(keys.len())].clone();
        let v = value(rng, STEP.get() as u64, big);
        ops.push(match rng.below(10) {
            0 | 1 => Op::Delete(k),
            2..=4 => Op::Put(k, v),
            _ => Op::Append(k, v),
        });
    }
    ops
}

/// A store and its handles read whole against the state each is of.
fn early_check(
    when: &str,
    (db, model): (&Db, &Model),
    others: &[(&str, &Reader, &Model)],
    keys: &[Vec<u8>],
    rng: &mut Rng,
    fails: &mut Vec<String>,
) {
    let mut asked = keys.to_vec();
    asked.extend(absent_around(&keys[..keys.len().min(20)], rng));
    for (name, src, model) in [("the writer", &**db, model)]
        .into_iter()
        .chain(others.iter().copied())
    {
        let name = format!("{name} {when}");
        check_keys(&name, src, model, &asked, fails);
        let mut ends = Ends {
            page: 1 + rng.below(40),
            keys: &asked,
            rng,
        };
        scanned_against(&name, src, model, &mut ends, fails);
    }
}

/// The store at `dir` opened and read whole against `model`, and written on.
fn early_reopened(
    when: &str,
    dir: &std::path::Path,
    cfg: &Cfg,
    model: &Model,
    keys: &[Vec<u8>],
    rng: &mut Rng,
    fails: &mut Vec<String>,
) -> Result<(), String> {
    let mut db = Db::open(dir, opts_z(cfg)).map_err(|e| format!("open {when}: {e}"))?;
    let h = db.reader().map_err(|e| format!("a handle {when}: {e}"))?;
    early_check(
        when,
        (&db, model),
        &[("a handle", &h, model)],
        keys,
        rng,
        fails,
    );
    let mut model = model.clone();
    let shown = Shown {
        states: Default::default(),
        done: Default::default(),
    };
    let ops = early_ops(rng, keys, 10, false);
    early_commit(&mut db, &ops, &mut model, &shown, rng)?;
    db.flush().map_err(|e| format!("a flush {when}: {e}"))?;
    let when = format!("{when}, written on");
    early_check(
        &when,
        (&db, &model),
        &[("a handle", &h, &model)],
        keys,
        rng,
        fails,
    );
    Ok(())
}

/// The configuration of store `n` of an early seed, and the generator of what
/// is done to it. The first of a seed, loaded in order under `Always`, is one
/// whose flush is due an early answer whatever the seed draws.
fn early_cfg(seed: u64, n: usize, want_cache: bool) -> (Cfg, Rng) {
    let at = seed.wrapping_mul(EARLY_STORES as u64) + n as u64;
    let (mut cfg, mut rng) = seed_draws(at, want_cache);
    cfg.in_place = false;
    // The load is one table, and its copy fits the bound on one.
    cfg.seal_bytes = [2 << 20, 8 << 20][rng.below(2)];
    cfg.keys = [3, 40, 300][rng.below(3)] + rng.below(100);
    if n < 2 || rng.chance(75) {
        cfg.bg = true;
        cfg.compact = true;
        cfg.promote = true;
        cfg.flush_partitions = true;
        cfg.partition_bytes = None;
        cfg.more.budget = None;
        if n < 2 && one_file_on() {
            cfg.more.sync_every = 0;
        }
    }
    if share_mode() != 2 {
        match n {
            0 | 1 => cfg.sync = [SyncPolicy::Always, SyncPolicy::EveryN(8)][n],
            _ if rng.chance(25) => cfg.sync = SyncPolicy::Explicit,
            _ => {}
        }
        // Only a held log goes without its frames.
        cfg.held_frames |= cfg.sync != SyncPolicy::Explicit;
    }
    (cfg, rng)
}

/// One small store: loaded, flushed as its first partition, and read at once
/// by the writer and by handles made before the load and after it, one in a
/// snapshot, with a cursor open since before the flush, while commits and a
/// second flush go on; then closed, crashed, or opened from a copy of its
/// directory.
fn early_store(
    seed: u64,
    n: usize,
    want_cache: bool,
    fails: &mut Vec<String>,
) -> Result<Early, String> {
    let (cfg, mut rng) = early_cfg(seed, n, want_cache);
    let mut out = Early::default();
    let keys = key_pool(&mut rng, cfg.keys);
    let dir = common::scratch(&format!("fuzz-early-{seed}-{n}"));
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(target_os = "linux")]
    let layer = cutfs::watch(&[&dir]);
    let err = |what: &str, e: supdb::Error| format!("{what}: {e}");
    let mut db = Db::create(&dir, opts_z(&cfg)).map_err(|e| err("create", e))?;
    db.set_merge_cut_bytes(cfg.merge_cut);
    census_gate(&db, zpages_forced());
    let shown = Arc::new(Shown {
        states: std::sync::Mutex::new(vec![Arc::new(Model::new())]),
        done: Default::default(),
    });
    let before = db.reader().map_err(|e| err("a handle", e))?;

    // The load: in order or not, one value a key or several, and in some
    // stores deletes and puts, whose piece the flush has to merge.
    let mixed = n >= 2 && rng.chance(20);
    let (ordered, several) = (n == 0 || (n > 1 && rng.chance(40)), rng.chance(50));
    let mut order: Vec<usize> = (0..keys.len()).collect();
    if ordered {
        order.sort_by(|&a, &b| keys[a].cmp(&keys[b]));
    } else {
        for i in (1..order.len()).rev() {
            order.swap(i, rng.below(i + 1));
        }
    }
    let mut load = Vec::new();
    for i in order {
        for _ in 0..if several { 1 + rng.below(4) } else { 1 } {
            let v = value(&mut rng, i as u64, cfg.big);
            load.push(Op::Append(keys[i].clone(), v));
        }
        if mixed && rng.chance(10) {
            load.extend(early_ops(&mut rng, &keys, 1, cfg.big));
        }
    }
    let mut model = Model::new();
    let batch = match n {
        1 => load.len(),
        _ => [1 + rng.below(20), 100, load.len()][rng.below(3)],
    };
    let each = n != 1 && rng.chance(20);
    for ops in load.chunks(if each { 1 } else { batch }) {
        early_commit(&mut db, ops, &mut model, &shown, &mut rng)?;
    }
    let explicit = matches!(cfg.sync, SyncPolicy::Explicit);
    let synced = explicit && rng.chance(70);
    if synced {
        db.sync().map_err(|e| err("the load's sync", e))?;
    }

    // Whether the flush is due its early answer, and its segments their copy:
    // the load's seal is the store's first, where a run the load began in
    // order and broke has none ahead of it. A run under a cipher is in the
    // log until its envelope is written, so one with commits unsynced is
    // answered behind its landing.
    let first = !db.in_flight().0 && db.levels() == (0, 0);
    let logged = under_cipher() && db.runs_unsynced().0 == Some(true);
    let due = first
        && !logged
        && !mixed
        && cfg.bg
        && cfg.compact
        && cfg.promote
        && cfg.flush_partitions
        && cfg.partition_bytes.is_none()
        && (!explicit || (synced && cfg.held_frames));
    let lends = due
        && cfg!(all(target_os = "linux", not(supdb_emulated)))
        && !under_cipher()
        && !one_file_on()
        && cfg.more.budget.is_none();
    // The first two of a seed are always held where they are due, so that no
    // seed's count of early answers is a race with the device.
    let held = due && cfg!(target_os = "linux") && (n < 2 || rng.chance(75));
    // A data file synced as its segment is written says no segment's end.
    let held = held && !(one_file_on() && cfg.more.sync_every != 0);
    let hold = Arc::new(Hold::default());
    if !held {
        hold.lift();
    }
    #[cfg(target_os = "linux")]
    layer.before_sync({
        let (hold, writer) = (hold.clone(), std::thread::current().id());
        let names_too = rng.chance(50);
        Arc::new(move |w: &str, p: &std::path::Path| {
            if std::thread::current().id() == writer {
                return;
            }
            let thread = common::panics::on();
            let segment = p.extension().is_some_and(|e| e == "sup" || e == "tmp");
            // The segment is an envelope under a cipher, and in the data file
            // of a store in one file.
            let one = one_file_on() && w == "fdatasync";
            let seal = thread.as_deref() == Some("supdb-seal") && (one || w == "fsync");
            let names = names_too && thread.as_deref() == Some("supdb-names");
            if (segment && w == "fsync") || seal || names {
                hold.wait();
            }
        })
    });

    // The readers, reading from before the flush on.
    let after = db.reader().map_err(|e| err("a handle", e))?;
    let mut reading = Reading {
        hold: hold.clone(),
        stop: Default::default(),
        reads: Default::default(),
        go_at: Arc::new(AtomicU64::new(u64::MAX)),
        threads: Vec::new(),
    };
    for (name, r) in [("made before the load", before), ("made after it", after)] {
        let (hold, stop, reads, go_at) = (
            reading.hold.clone(),
            reading.stop.clone(),
            reading.reads.clone(),
            reading.go_at.clone(),
        );
        let (keys, shown, mut rng) = (keys.clone(), shown.clone(), Rng::new(rng.next()));
        reading.threads.push(std::thread::spawn(move || {
            // The hold goes with the thread that counts to its end.
            struct Lift(Arc<Hold>);
            impl Drop for Lift {
                fn drop(&mut self) {
                    self.0.lift();
                }
            }
            let _lift = Lift(hold.clone());
            while !stop.load(Ordering::SeqCst) {
                if let Err(e) = early_read(&r, &keys, &shown, &mut rng) {
                    return vec![format!("a handle {name}: {e}")];
                }
                if reads.fetch_add(1, Ordering::SeqCst) >= go_at.load(Ordering::SeqCst) {
                    hold.lift();
                }
            }
            Vec::new()
        }));
    }
    let snap = db.reader().map_err(|e| err("a handle", e))?;
    snap.snapshot();
    let snapped = model.clone();
    let from = keys[rng.below(keys.len())].clone();
    let open = db.reader().map_err(|e| err("a handle", e))?;
    let mut cursor = Held::new(open, &from, [usize::MAX, 20][rng.below(2)], &model);
    cursor.read(rng.below(4), fails)?;

    db.flush().map_err(|e| err("the first flush", e))?;
    let answered = db.seal_waits().drains_early;
    if due {
        out.due = 1;
        out.held = u64::from(held);
        out.shuffled = u64::from(!ordered);
        out.policies[match cfg.sync {
            SyncPolicy::Always => 0,
            SyncPolicy::EveryN(_) => 1,
            SyncPolicy::Explicit => 2,
        }] = 1;
        // Unheld, its syncs may have answered ahead of the flush's ask.
        if held && (answered != 1 || hold.outwaited.load(Ordering::SeqCst)) {
            fail(
                fails,
                format!("{answered} early answers of a flush due one"),
            );
        }
    }
    let fresh = db.reader().map_err(|e| err("a handle", e))?;
    // The hold lifted once every read below has been made over the copies, or
    // by the threads' own count, wherever the writer is by then.
    let whole = held && lends && (n < 2 || rng.chance(50));
    let lift = match whole {
        true => u64::MAX,
        false => reading.reads.load(Ordering::SeqCst) + rng.below(300) as u64,
    };
    reading.go_at.store(lift, Ordering::SeqCst);
    for k in keys.iter().take(1 + rng.below(40)) {
        check_keys(
            "the writer at once",
            &db,
            &model,
            std::slice::from_ref(k),
            fails,
        );
        check_keys(
            "a fresh handle at once",
            &fresh,
            &model,
            std::slice::from_ref(k),
            fails,
        );
    }
    // Behind the reads at once: the counts it takes wait for the landing.
    note_event("flush", &db, &db);
    let mut copy = None;
    if whole {
        out.copied = 1;
        common::wait_for("the segments read from memory", || {
            let k = &keys[rng.below(keys.len())];
            check_keys(
                "a fresh handle",
                &fresh,
                &model,
                std::slice::from_ref(k),
                fails,
            );
            db.seal_waits().landings_copied == 1 || !fails.is_empty()
        });
        if db.seal_waits().copies_back != 0 {
            fail(fails, "a file put back ahead of its sync".into());
        }
        let others = [
            ("a handle", &fresh, &model),
            ("a snapshot", &snap, &snapped),
        ];
        early_check(
            "over the copies",
            (&db, &model),
            &others,
            &keys,
            &mut rng,
            fails,
        );
        cursor.read(1 + rng.below(20), fails)?;
        for _ in 0..rng.below(3) {
            let ops = early_ops(&mut rng, &keys, 20, cfg.big);
            early_commit(&mut db, &ops, &mut model, &shown, &mut rng)?;
        }
        // The directory as it stands, nothing of the store's moving in it:
        // copied, as a crash of the process leaves it, or laid as a cut of
        // the power does.
        if rng.chance(50) {
            if cfg.sync != SyncPolicy::Always {
                db.sync().map_err(|e| err("a sync beside the seal", e))?;
            }
            let to = common::scratch(&format!("fuzz-early-copy-{seed}-{n}"));
            #[cfg(target_os = "linux")]
            if rng.chance(50) {
                std::fs::create_dir_all(&to).map_err(|e| format!("mkdir: {e}"))?;
                layer.cut_now();
                let mode = match rng.below(3) {
                    0 => cutfs::Mode::Drop,
                    _ => cutfs::Mode::Tear(rng.next()),
                };
                layer.restore_into(mode, &to);
                out.ends[3] = 1;
            }
            if out.ends[3] == 0 {
                common::copy_dir(&dir, &to);
            }
            copy = Some((to, model.clone()));
        }
        hold.lift();
    }

    // What goes on beside the landing.
    for _ in 0..rng.below(6) {
        let ops = early_ops(&mut rng, &keys, 30, cfg.big);
        early_commit(&mut db, &ops, &mut model, &shown, &mut rng)?;
        let k = keys[rng.below(keys.len())].clone();
        check_keys("a fresh handle beside", &fresh, &model, &[k], fails);
        cursor.read(rng.below(5), fails)?;
    }
    if rng.chance(70) {
        db.flush().map_err(|e| err("the second flush", e))?;
        note_event("a second flush", &db, &db);
    }
    let others = [
        ("a handle", &fresh, &model),
        ("a snapshot", &snap, &snapped),
    ];
    early_check(
        "beside the landing",
        (&db, &model),
        &others,
        &keys,
        &mut rng,
        fails,
    );
    while cursor.read(50, fails)? {}
    hold.lift();
    common::wait_for("the seals' landings", || !db.in_flight().0);
    let w = db.seal_waits();
    out.drains_early = answered;
    (out.landings_copied, out.copies_back) = (w.landings_copied, w.copies_back);
    // A copy whose syncs answer before it is published is put back and
    // counts no landing.
    if w.landings_copied > w.copies_back {
        let of = (w.landings_copied, w.copies_back);
        fail(
            fails,
            format!("{} landings copied, {} put back", of.0, of.1),
        );
    }
    let others = [
        ("a handle", &fresh, &model),
        ("a snapshot", &snap, &snapped),
    ];
    early_check(
        "behind the landing",
        (&db, &model),
        &others,
        &keys,
        &mut rng,
        fails,
    );
    for b in reading.end() {
        fail(fails, b);
    }

    // The end.
    drop((cursor, snap, fresh, reading));
    if rng.chance(50) {
        if cfg.sync != SyncPolicy::Always {
            db.sync().map_err(|e| err("the last sync", e))?;
        }
        out.ends[1] = 1;
        db.crash();
    } else {
        out.ends[0] = 1;
        db.close().map_err(|e| err("the close", e))?;
    }
    #[cfg(target_os = "linux")]
    drop(layer);
    early_reopened("reopened", &dir, &cfg, &model, &keys, &mut rng, fails)?;
    if let Some((to, model)) = copy {
        out.ends[2] = 1 - out.ends[3];
        early_reopened(
            "opened from a copy",
            &to,
            &cfg,
            &model,
            &keys,
            &mut rng,
            fails,
        )?;
        let _ = std::fs::remove_dir_all(&to);
    }
    if fails.is_empty() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    Ok(out)
}

/// One early seed: its stores one after another, and what they came to, which
/// the seed holds to having met what it is a test of.
fn run_early(seed: u64, want_cache: bool) -> Result<Early, String> {
    let mut sum = Early::default();
    for n in 0..EARLY_STORES {
        STEP.set(n as i64);
        LOG.with_borrow_mut(|l| *l = Log::default());
        let heard = common::panics::seen();
        let mut fails = Vec::new();
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            early_store(seed, n, want_cache, &mut fails)
        }));
        let at = format!(
            "[store {n} of {EARLY_STORES}] [cfg {}{}]",
            cfg_line(&early_cfg(seed, n, want_cache).0),
            pin_note()
        );
        match run {
            Ok(Ok(s)) if fails.is_empty() && common::panics::seen() == heard => sum.add(&s),
            Ok(Ok(_)) if fails.is_empty() => {
                return Err(format!("a thread of the store's panicked {at}"))
            }
            Ok(r) => {
                fails.extend(r.err());
                fails.truncate(4);
                return Err(format!("{} {at}", fails.join("; ")));
            }
            Err(p) => return Err(format!("PANIC {} {at}", panic_text(p.as_ref()))),
        }
    }
    // Stores in one file and under a cipher lend no copy, and a log held
    // with no frames answers no flush early. Asked of a seed where its syncs
    // are held: elsewhere they may answer ahead of a flush's ask.
    let answers = cfg!(target_os = "linux") && share_mode() != 2;
    let lends = answers && cfg!(not(supdb_emulated)) && !under_cipher() && !one_file_on();
    let least = |on: bool| u64::from(on);
    if sum.drains_early < sum.held.max(least(answers))
        || sum.landings_copied < sum.copied.max(least(lends))
        || sum.copies_back < sum.copied.max(least(lends))
    {
        return Err(format!("the seed met too few early answers: {sum:?}"));
    }
    Ok(sum)
}

/// Small stores whose first flush is answered ahead of its segments' syncs,
/// read at once (`Options::drain_lands_copied`).
#[test]
fn early_range() {
    known_switches();
    let from = env_u64("ZFUZZ_FROM").unwrap_or(0);
    let to = env_u64("ZFUZZ_TO").unwrap_or(from + DEFAULT_SEEDS);
    let list = switch("ZFUZZ_SEEDS").and_then(|v| numbers(&v));
    let seeds: Vec<u64> = list.unwrap_or_else(|| (from..to).collect());
    assert!(!seeds.is_empty(), "no seed from {from} to {to}");
    let want_cache = switch("ZFUZZ_CACHE").is_some();
    let (mut sum, mut bad) = (Early::default(), Vec::new());
    for seed in seeds {
        match run_early(seed, want_cache) {
            Ok(s) => {
                if env_flag("ZFUZZ_VERBOSE") {
                    eprintln!("early seed {seed}: {s:?}");
                }
                sum.add(&s);
            }
            Err(e) => {
                eprintln!("FAIL: seed {seed}: {e}");
                bad.push(seed);
            }
        }
    }
    eprintln!("seeds {from}..{to}: early {sum:?}");
    assert!(bad.is_empty(), "{} seeds failed: {bad:?}", bad.len());
}
