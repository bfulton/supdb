//! One run: the floors, then the ladder, times the arms, times the reps,
//! into a row.
//!
//! Every arm in one process, interleaved one round at a time, so a machine
//! that drifts drifts across all of them rather than into one, and each
//! round in an order of its own (`rep_order`), so that no arm's pass
//! follows the same arm's in every rep. A rep is one
//! complete pass of every workload for one arm; rep zero is a warmup and is
//! discarded, because the first touch of a fresh file pays for allocation
//! and first-fault costs that no steady state repeats -- and a run whose
//! every pass has a process of its own runs none (`first_rep`).
//!
//! What a run measures it writes to a ledger as it goes (`ledger`), one
//! fragment a pass and one a rep, and the row is the ledger's merge: a run
//! that was cut is taken up from its last whole rep (`bench run --resume`),
//! and a pass the bound's kill takes is a cell of the row (`PassOutcome`),
//! not the end of the run.

use crate::absent::{self, load as load_absent};
use crate::bound::{Bound, BoundStat};
use crate::duet::Clock;
use crate::engines::{self, Batch, Engine, Features, ZState};
use crate::env::{self, IoCounters};
use crate::gate;
use crate::hist::Hist;
use crate::ledger::{Head, Ledger, RepState};
use crate::memory::{self, Memory};
use crate::multi::{self, Multi, HELDOUT_WORKLOAD, MULTI_WORKLOAD};
use crate::row::{
    Asked, ColdRefused, Commits, Cut, Guarantee, Kill, MachineInfo, Measurement, Resumption, Row,
};
use crate::workload::{Draws, KeyDist, KeyGen, KeyMap, KeyShape, Payload, Permutation, Rng};
use crate::wrote::{Write, Wrote};
use crate::ycsb;
use crate::{ladder_from, Scale};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::os::unix::fs::FileExt as _;
#[cfg(target_os = "linux")]
use std::os::unix::io::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Every record the suite writes is this key and this value, so a figure
/// can turn a byte rate into an entry rate and a key count into bytes.
pub const KEY_SIZE: usize = 16;

/// A call of a pass's body at the keys' width (`KeyMap::width`), chosen
/// once at the pass's entry: `f::<N>(...)` with `N` sixteen, for the
/// numbered keys and the ids, or `KEY_MAX`, for the long keys. A key is
/// made into an array of the shape's width, so the sixteen-byte shapes'
/// passes are the code they were before keys had more than one length,
/// with no branch on the shape and no length carried with a key.
macro_rules! by_width {
    ($w:expr, $f:ident :: <N> ( $($a:expr),* $(,)? )) => {
        match $w {
            16 => $f::<16>($($a),*),
            crate::workload::KEY_MAX => {
                crate::run::apart(|| $f::<{ crate::workload::KEY_MAX }>($($a),*))
            }
            w => Err(format!("no pass is built for keys of {w} bytes")),
        }
    };
}
pub(crate) use by_width;

/// The call of a pass of the long keys, kept out of the caller the
/// sixteen-byte pass is inlined into, so that the default shape's pass is
/// laid out as it was while the keys had one width.
#[cold]
#[inline(never)]
pub(crate) fn apart<R>(f: impl FnOnce() -> R) -> R {
    f()
}
pub const VALUE_SIZE: usize = 100;
/// The records of a load's commit, at every rung and for every engine.
pub const BATCH: usize = 1_000;
/// The fraction of each value that compresses, the suite's half
/// (`Plan::compress`).
pub const COMPRESS: f64 = 0.5;

/// The arm name the floors are recorded under: no engine ran.
pub const FLOOR_ARM: &str = "floor";

/// The reader-thread counts `read` and `scan` run at beside their
/// single-threaded pass, each a quantity of its own (`reads_per_s_2t`)
/// on the same workload, so a row shows where an arm's throughput stops
/// scaling: two, doubling, and one fewer than the machine's cores as the
/// top. The top was the core count, and a pass with as many readers as
/// cores shares them with the harness's thread, the engines' own threads
/// and the host: its cells read two to four times the spread of the
/// counts below, for every engine, and our ratio to LMDB on them swung
/// from 0.65x to 2.1x across rows where the counts below sat within a
/// fifth. The counts derive from the class's core count, which the class
/// is keyed on, so a class runs one set and names one set of quantities,
/// and a machine of two cores runs none. `gate::higher_is_better` names
/// the threaded quantities by their suffix, and its test derives the
/// counts from here.
pub fn thread_counts(cpus: usize) -> Vec<usize> {
    let top = cpus.saturating_sub(1);
    let mut counts = Vec::new();
    let mut t = 2;
    while t < top {
        counts.push(t);
        t *= 2;
    }
    if top >= 2 {
        counts.push(top);
    }
    counts
}

/// The quantity `base` measured over `threads` reader threads:
/// `reads_per_s_4t`.
pub fn threaded_quantity(base: &str, threads: usize) -> String {
    format!("{base}_{threads}t")
}

/// The thread count a quantity's name carries, or none for a
/// single-threaded quantity.
pub fn threads_of(quantity: &str) -> Option<usize> {
    let (base, count) = quantity.rsplit_once('_')?;
    if !matches!(base, "reads_per_s" | "entries_per_s" | "ops_per_s") {
        return None;
    }
    count.strip_suffix('t')?.parse().ok()
}

/// The five counts a bounded row records around every timed phase, per
/// operation of the phase: the operating threads' own device bytes and
/// major faults, the rest of the process's device bytes (the merges'
/// streaming, a comparator's background jobs), the group's refaults, and
/// the device's read latency over the phase. Each is one count and never
/// a sum of two, so a reader can tell the engine's reads from the
/// kernel's readahead and both from the comparator's compaction.
pub const COUNTS: [(&str, &str); 5] = [
    ("read_bytes_per_op", "B/op"),
    ("majfaults_per_op", "faults/op"),
    ("bg_read_bytes_per_op", "B/op"),
    ("refaults_per_op", "refaults/op"),
    ("read_us_per_io", "us/io"),
];

/// Whether a quantity is the count of samples a tail was taken over: a
/// load's or the rewrite's commits, the rewrite's reads. A read pass's
/// tail is over its operations (`is_ops`).
pub fn is_tail_count(quantity: &str) -> bool {
    matches!(quantity, "commits" | "reads" | "rewrites")
}

/// Whether a quantity is a phase's operations (`Counting::ops`): `ops`
/// under the phase's thread or lag suffix, or none.
pub fn is_ops(quantity: &str) -> bool {
    quantity == "ops"
        || quantity.strip_prefix("ops_").is_some_and(|s| {
            s.strip_suffix('t')
                .is_some_and(|n| n.parse::<usize>().is_ok())
                || is_lag_suffix(s)
        })
}

/// Whether a quantity is a phase's seconds (`Counting::secs`): `secs` under
/// the phase's thread or lag suffix, or none. A record of how long the
/// pass lasted, judged by nothing but the minimum (`MIN_PASS_SECS`,
/// `gate::short_passes`).
pub fn is_secs(quantity: &str) -> bool {
    quantity
        .strip_prefix("secs")
        .is_some_and(|rest| rest.is_empty() || is_ops(&format!("ops{rest}")))
}

/// The CPU a phase took an operation, in microseconds, over every thread of
/// the process, the engine's own background ones among them
/// (`Counting::end`), under the phase's thread or lag suffix.
pub const CPU_PER_OP: &str = "cpu_us_per_op";

/// Whether a quantity is a phase's CPU an operation (`CPU_PER_OP`). Its
/// wall is what the rate is; this is what of it, and of the threads beside
/// it, was work, which a rate alone does not say where another core paid.
pub fn is_cpu(quantity: &str) -> bool {
    quantity
        .strip_prefix(CPU_PER_OP)
        .is_some_and(|rest| rest.is_empty() || is_ops(&format!("ops{rest}")))
}

/// Whether a phase's CPU is its operations' to divide: every phase's but
/// two kinds. The cold reads walk every core's caches over before each
/// round and read rounds of a control between them, and the updates beside
/// reads, offered at a rate or not, are two kinds of operation at once, in
/// shares that move with the rates.
fn cpu_is_of_ops(workload: &str) -> bool {
    workload != COLD_WORKLOAD && !is_beside_unpaced(workload) && !is_beside_paced(workload)
}

/// The phase a lag point's burst is timed under (`lag_sweep`): its rate is
/// the point's `updates_per_s_upd<N>pct` under `scan-lag`, its operations
/// and its seconds under this name.
pub const LAG_BURST: &str = "lag-burst";

/// The phase a workload of keys of several values times its appends under
/// (`multi::append`), apart from its reads, which are the workload's own.
pub fn append_phase(workload: &str) -> String {
    format!("{workload}-append")
}

/// The phase a workload's reads are timed one by one under, apart from the
/// pass that gives their rate: `READ_LATENCY`'s name for any workload.
pub fn latency_phase(workload: &str) -> String {
    format!("{workload}-latency")
}

/// The cell holding the seconds of the window a rate cell was taken over,
/// as (workload, quantity), or none for a quantity that is no pass's rate.
/// A rate is `<base>_per_s` under a suffix or none, and its seconds are
/// `secs` under the same suffix and workload, but where one window gives
/// a workload two rates: a lag point's burst is its own phase
/// (`LAG_BURST`), a workload of several values' appends are theirs
/// (`append_phase`), and the tails beside the segment work time both
/// their rates over the one rewrite.
pub fn secs_cell(workload: &str, quantity: &str) -> Option<(String, String)> {
    let i = quantity.find("_per_s")?;
    let (base, suffix) = (&quantity[..i], &quantity[i + "_per_s".len()..]);
    if !(suffix.is_empty() || suffix.starts_with('_')) {
        return None;
    }
    let secs = format!("secs{suffix}");
    Some(match (workload, base) {
        ("scan-lag", "updates") => (LAG_BURST.to_string(), secs),
        (w, "ops") if w == MULTI_WORKLOAD || w == HELDOUT_WORKLOAD => (append_phase(w), secs),
        _ => (workload.to_string(), secs),
    })
}

/// Whether the minimum a pass lasts (`MIN_PASS_SECS`) governs a phase's
/// window, by the workload its seconds are under: every phase but two
/// whose length is their definition. A lag point's burst is the point's
/// share of the store, once, which a longer burst would make another
/// point; and a cold read is a round of a few hundred gets after a churn
/// of the machine's caches, which a longer round reads warm. Their seconds
/// are recorded as every phase's are; what would make their cells ride
/// out a stall is open (`ROADMAP.md`).
pub fn min_pass_governs(workload: &str) -> bool {
    workload != LAG_BURST && workload != COLD_WORKLOAD
}

/// The count a quantity's name is, under a thread suffix (`_3t`) or a lag
/// suffix (`_upd10pct`, `lag_suffix`) or none, or `None` for a quantity that
/// is not one of the five. The suffixes are the ones the rates on the same workloads
/// carry, so a count sits beside the rate it was taken around.
pub fn count_of(quantity: &str) -> Option<&'static str> {
    let base = COUNTS.iter().map(|(b, _)| *b).find(|b| {
        quantity == *b
            || quantity
                .strip_prefix(*b)
                .and_then(|rest| rest.strip_prefix('_'))
                .is_some_and(|s| {
                    s.strip_suffix('t')
                        .is_some_and(|n| n.parse::<usize>().is_ok())
                        || is_lag_suffix(s)
                })
    })?;
    Some(base)
}

/// The suffix of a lag point's quantities, `pct` of the store's keys written
/// again before it. A banked row's is `_lag<N>pct`, whose updates were drawn
/// with repeats and left more than a third of the keys as they were at a
/// hundred: a cell of its own, but for the drained point's (`Row::read`).
pub fn lag_suffix(pct: u64) -> String {
    format!("_upd{pct}pct")
}

/// Whether `s` is a lag point's suffix less its underscore, today's or a
/// banked row's.
pub fn is_lag_suffix(s: &str) -> bool {
    s.strip_prefix("upd")
        .or_else(|| s.strip_prefix("lag"))
        .and_then(|s| s.strip_suffix("pct"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A count's unit, by its base name.
fn count_unit(base: &str) -> &'static str {
    COUNTS
        .iter()
        .find(|(b, _)| *b == base)
        .map_or("?", |(_, u)| u)
}

/// Which of a pass's phases run. Every phase in a row; `bench ab
/// --passes` names a subset, for a question one phase answers at a rung
/// where the whole pass is an hour. The loads are one name, since the
/// second store exists for the shuffled load and the lag sweep, and is
/// built only when one of them runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Passes {
    pub load: bool,
    pub read: bool,
    pub read_threaded: bool,
    pub scan: bool,
    pub scan_threaded: bool,
    pub mixes: bool,
    pub scan_mixed: bool,
    /// The second mix family, `mix100s-A..F`, after `scan-mixed`.
    pub mixes_scrambled: bool,
    pub lag: bool,
    /// The recovery workloads, `recover` and `recover-shuffled`, each on
    /// a store of its own that a process loaded and was killed over
    /// (`recover_store`). Absent from a plan written before the
    /// workloads, where it reads as off.
    #[serde(default)]
    pub recover: bool,
    /// The threaded mixes, `threads-A` and its kin (`THREADED`): gets and
    /// puts from several threads at once, on a store of their own, for
    /// every arm. In no row of the series: off in `all`, and run where
    /// `--passes` names them, for what they cost every arm (`DESIGN.md`).
    #[serde(default)]
    pub mixes_threaded: bool,
    /// The threaded mixes for the arms of the guarantee FASTER's is
    /// (`Guarantee::Memory`) alone, whose comparator's own benchmark they
    /// are and whose commits reach no device, so that they cost a row a
    /// minute where every arm's cost it as much again as the row
    /// (`threaded_runs`). A row's in core: on in `all`, off in a pairing,
    /// which runs them where they are named, and off in a list of passes.
    /// Absent from a plan written before it, where it reads as off.
    #[serde(default)]
    pub threads_held: bool,
    /// The cold point reads (`cold_reads`): gets of keys read once each,
    /// on every core's caches walked over before each round, on the
    /// store the mixes leave. In core alone. Absent from a plan written
    /// before it, where it reads as off.
    #[serde(default)]
    pub read_cold: bool,
    /// The tails beside the segment work (`beside_rewrite`): point reads
    /// on one thread while the arm's own handle rewrites the store, each
    /// read and each commit timed. Absent from a plan written before it,
    /// where it reads as off.
    #[serde(default)]
    pub beside: bool,
    /// The same reads beside updates offered at a stated rate
    /// (`BESIDE_RATES`), every arm's the same. Absent from a plan written
    /// before it, where it reads as off.
    #[serde(default)]
    pub beside_paced: bool,
    /// Keys of several values (`multi`), on a store of their own. Absent
    /// from a plan written before it, where it reads as off.
    #[serde(default)]
    pub multi: bool,
    /// The ordered load written as puts (`load-put`), on a store of its
    /// own. Absent from a plan written before it, where it reads as off.
    #[serde(default)]
    pub load_put: bool,
    /// The point reads of keys that are not there (`absent`), on a store of
    /// their own. Absent from a plan written before it, where it reads as
    /// off.
    #[serde(default)]
    pub read_absent: bool,
    /// What the arm holds in memory (`memory`), in a process and on a store
    /// of its own beside the pass's: run where each pass has a process of
    /// its own to stand beside, or it is asked for by name, and in no
    /// pairing that does not name it. Absent from a plan written before it,
    /// where it reads as off.
    #[serde(default)]
    pub memory: bool,
    /// YCSB's six workloads as YCSB runs them (`ycsb`), on two stores of
    /// their own. In core alone, and in a pairing where it is named: a
    /// durable commit an operation is the device's time. Absent from a plan
    /// written before it, where it reads as off.
    #[serde(default)]
    pub ycsb: bool,
    /// The held-out workload (`multi::HELDOUT`), on a store of its own:
    /// never in a pairing nor in a row but a release's (`--release`), and
    /// not a name `--passes` takes.
    #[serde(default)]
    pub heldout: bool,
}

impl Passes {
    pub const NAMES: [&'static str; 19] = [
        "load",
        "read",
        "read-threaded",
        "scan",
        "scan-threaded",
        "mixes",
        "scan-mixed",
        "mixes-scrambled",
        "read-cold",
        "lag",
        "recover",
        "mixes-threaded",
        "beside",
        "beside-paced",
        "multi",
        LOAD_PUT_WORKLOAD,
        "ycsb",
        absent::WORKLOAD,
        memory::WORKLOAD,
    ];

    pub fn all() -> Passes {
        Passes {
            load: true,
            read: true,
            read_threaded: true,
            scan: true,
            scan_threaded: true,
            mixes: true,
            scan_mixed: true,
            mixes_scrambled: true,
            lag: true,
            recover: true,
            mixes_threaded: false,
            threads_held: true,
            read_cold: true,
            beside: true,
            beside_paced: true,
            multi: true,
            load_put: true,
            read_absent: true,
            memory: true,
            ycsb: true,
            heldout: false,
        }
    }

    /// What a pairing runs where it names no passes (`bench ab`): every
    /// pass but the recovery workloads and YCSB's, which load two stores
    /// more an arm a rep each and are run by the pairing that asks for
    /// them, and the threaded mixes, which a pairing names.
    pub fn paired() -> Passes {
        Passes {
            recover: false,
            ycsb: false,
            threads_held: false,
            memory: false,
            ..Passes::all()
        }
    }

    /// A release's row (`bench run --release`): every pass of a row and the
    /// held-out workload, which nothing else runs.
    pub fn release() -> Passes {
        Passes {
            heldout: true,
            ..Passes::all()
        }
    }

    /// These passes as they were named, refused where one of them runs under no
    /// bound and there is one: the store would be loaded and nothing of what
    /// was asked for measured.
    pub fn under(self, bounded: bool) -> Result<Passes, String> {
        let none = [
            ("read-cold", self.read_cold),
            ("mixes-threaded", self.mixes_threaded),
        ];
        match none.iter().find(|p| bounded && p.1) {
            Some((name, _)) => Err(format!("{name} runs under no bound")),
            None => Ok(self),
        }
    }

    /// Whether `arm`'s pass runs the threaded mixes: named for every arm,
    /// or a row's for an arm of FASTER's guarantee (`threads_held`).
    pub fn threaded_runs(&self, arm: &str) -> bool {
        self.mixes_threaded
            || (self.threads_held && engines::guarantee(arm) == Some(Guarantee::Memory))
    }

    /// The passes a row of `scale` runs where none are named. The recovery
    /// workloads are the in-core scales' until a bounded row is taken with
    /// them on purpose.
    pub fn of(scale: Scale) -> Passes {
        if scale == Scale::Ooc {
            Passes {
                memory: true,
                ..Passes::paired()
            }
        } else {
            Passes::all()
        }
    }

    /// These passes less the ones `list` names (`bench run --without`): a
    /// row's own passes with some taken out, which a list of names cannot
    /// say, since a list turns on what it names and nothing else, the
    /// threaded mixes for every arm among the names and the row's own
    /// (`threads_held`) among none. For a pairing whose head names a pass
    /// its base does not: the head runs its row less that pass, and the
    /// base its row. A name not among `NAMES` is refused as `parse`
    /// refuses it, and so is `mixes-threaded`, which no row runs.
    pub fn without(mut self, list: &str) -> Result<Passes, String> {
        let named = Passes::parse(list)?;
        if named.mixes_threaded {
            return Err(
                "mixes-threaded is in no row, so there is none to take it out of".to_string(),
            );
        }
        self.load &= !named.load;
        self.read &= !named.read;
        self.read_threaded &= !named.read_threaded;
        self.scan &= !named.scan;
        self.scan_threaded &= !named.scan_threaded;
        self.mixes &= !named.mixes;
        self.scan_mixed &= !named.scan_mixed;
        self.mixes_scrambled &= !named.mixes_scrambled;
        self.read_cold &= !named.read_cold;
        self.lag &= !named.lag;
        self.recover &= !named.recover;
        self.beside &= !named.beside;
        self.beside_paced &= !named.beside_paced;
        self.multi &= !named.multi;
        self.load_put &= !named.load_put;
        self.read_absent &= !named.read_absent;
        self.memory &= !named.memory;
        self.ycsb &= !named.ycsb;
        Ok(self)
    }

    /// The passes that are on, by their names, with the two no list names:
    /// `threads-held`, a row's threaded mixes for the arms of FASTER's
    /// guarantee, and `heldout`. What `bench run --print-plan` prints.
    pub fn on(&self) -> Vec<&'static str> {
        [
            (self.load, "load"),
            (self.read, "read"),
            (self.read_threaded, "read-threaded"),
            (self.scan, "scan"),
            (self.scan_threaded, "scan-threaded"),
            (self.mixes, "mixes"),
            (self.scan_mixed, "scan-mixed"),
            (self.mixes_scrambled, "mixes-scrambled"),
            (self.read_cold, "read-cold"),
            (self.lag, "lag"),
            (self.recover, "recover"),
            (self.mixes_threaded, "mixes-threaded"),
            (self.threads_held, "threads-held"),
            (self.beside, "beside"),
            (self.beside_paced, "beside-paced"),
            (self.multi, "multi"),
            (self.load_put, LOAD_PUT_WORKLOAD),
            (self.ycsb, "ycsb"),
            (self.read_absent, absent::WORKLOAD),
            (self.memory, memory::WORKLOAD),
            (self.heldout, "heldout"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect()
    }

    /// A comma-separated list of `NAMES`; a name not among them is an
    /// error naming it, and an empty list is one too.
    pub fn parse(list: &str) -> Result<Passes, String> {
        let mut p = Passes {
            load: false,
            read: false,
            read_threaded: false,
            scan: false,
            scan_threaded: false,
            mixes: false,
            scan_mixed: false,
            mixes_scrambled: false,
            lag: false,
            recover: false,
            mixes_threaded: false,
            threads_held: false,
            read_cold: false,
            beside: false,
            beside_paced: false,
            multi: false,
            load_put: false,
            read_absent: false,
            memory: false,
            ycsb: false,
            heldout: false,
        };
        let mut any = false;
        for name in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            any = true;
            match name {
                "load" => p.load = true,
                "read" => p.read = true,
                "read-threaded" => p.read_threaded = true,
                "scan" => p.scan = true,
                "scan-threaded" => p.scan_threaded = true,
                "mixes" => p.mixes = true,
                "scan-mixed" => p.scan_mixed = true,
                "mixes-scrambled" => p.mixes_scrambled = true,
                "read-cold" => p.read_cold = true,
                "lag" => p.lag = true,
                "recover" => p.recover = true,
                "mixes-threaded" => p.mixes_threaded = true,
                "beside" => p.beside = true,
                "beside-paced" => p.beside_paced = true,
                "multi" => p.multi = true,
                LOAD_PUT_WORKLOAD => p.load_put = true,
                "ycsb" => p.ycsb = true,
                absent::WORKLOAD => p.read_absent = true,
                memory::WORKLOAD => p.memory = true,
                "heldout" => {
                    return Err(
                        "the held-out workload is read only at a release (bench run --release), \
                         never in a pairing or a list of passes"
                            .to_string(),
                    )
                }
                other => {
                    return Err(format!(
                        "no pass named {other:?}; the passes are {}",
                        Passes::NAMES.join(",")
                    ))
                }
            }
        }
        if !any {
            return Err(format!(
                "--passes names no pass; the passes are {}",
                Passes::NAMES.join(",")
            ));
        }
        Ok(p)
    }
}

/// The smallest bound a run accepts: the floors alone hold a 64 MiB
/// chase buffer, a prime of at least 16 MiB and the stores' own tables,
/// and a bound below this is one the floors cannot run under, refused
/// before anything is measured.
pub const MIN_BOUND_BYTES: u64 = 256 << 20;

/// The default divisor of a bounded run's read operations
/// (`Plan::ops_div`). Thirty for a while: at ten million keys that made a
/// read pass of some two seconds, and an engine that reads its own faults
/// to choose a form (`supdb`, the controller its default), with a census that ticks once a
/// second and an entry that needs a sample, reached SUSPECT as the pass
/// ended and acted in none of them -- a pass shorter than the engine's
/// own adaptation measures the engine before it has adapted. Ten keeps a
/// pass at ten million keys in the tens of seconds for every arm, and the
/// row's time in the hour.
pub const OOC_OPS_DIV: u64 = 10;

#[derive(Clone, Serialize, Deserialize)]
pub struct Plan {
    pub scale: Scale,
    pub arms: Vec<String>,
    /// The ladder's top rung, in keys. The ladder rounds up to a rung.
    pub top: u64,
    /// The ladder's bottom rung, in keys, rounded up to a rung the same way
    /// `top` is. Zero is the whole ladder. Above zero the run measures only
    /// the rungs from here up, for when the cheap ones cost hours and answer
    /// a question that was already answered.
    pub bottom: u64,
    pub reps: usize,
    pub value_size: usize,
    pub batch: usize,
    pub scan_len: usize,
    /// The reader-thread counts of this machine's class (`thread_counts`).
    pub threads: Vec<usize>,
    /// What the read passes' operation counts are divided by: one at
    /// quick and full, where every count is the rung's. Out of core a
    /// point read is a device read of a few milliseconds, so `size` of
    /// them at ten million keys is hours a pass, and a divided count
    /// (`divided`) measures the same regime in minutes; the loads and the
    /// lag bursts are never divided, since a store is built whole or not
    /// at all.
    pub ops_div: u64,
    /// Whether `ops_div` is the base of a divisor each rung takes from its
    /// store's ratio to the bound (`at_rung`): a bounded row's, so that a
    /// store several times its bound, every read of which waits on the
    /// device, reads as many operations a pass as one at the bound reads
    /// in the same time. Absent from a plan written before it, where it
    /// reads as off and `ops_div` is every rung's.
    #[serde(default)]
    pub ratio_div: bool,
    /// The fraction of each value that is a repeated phrase and so compresses
    /// (`Payload`'s compressibility): the suite's half by default. A control at
    /// 0.0 stores the same number of bytes that nothing can shrink, which is
    /// what a compact form of the records is priced against.
    pub compress: f64,
    /// What the stores' keys are (`KeyShape`): numbered keys in
    /// every row of the series so far, or random ids, over which the same
    /// workloads run from the same indexes (`Plan::keymap`).
    #[serde(default)]
    pub keys: KeyShape,
    /// The memory bound the run measures under, entered before the plan
    /// was made (`bound::Bound`), or none.
    pub bound: Option<Bound>,
    /// Which phases a pass runs: every one for a row, since `run` records
    /// each phase's quantity whether it ran or not, and a subset only
    /// through `ab`, which pairs what ran.
    pub passes: Passes,
    /// Whether each arm's rep runs in a process of its own
    /// (`pass_in_child`): the bounded scale's default, since the arms
    /// share one process otherwise and what each store leaves in the
    /// allocator past its trim, twenty to thirty megabytes a store, is
    /// under the bound for every arm after it -- the fifth arm of a rep
    /// opened 0.3 GB above the first at ten million keys and the kernel
    /// killed it at its own full rewrite, where the same arm runs alone
    /// under the same bound. In core the arms share the process as they
    /// always have, so the quick and full rows' conditions are unchanged.
    /// `--fresh-process` and `--one-process` set it either way.
    pub fresh_process: bool,
    /// The least a timed pass lasts, in seconds (`stretch`):
    /// `MIN_PASS_SECS`, which the gate holds every row to. Lower only for a
    /// look that is not the series' and for the tests' small stores
    /// (`--min-pass-ms`); a row made under less is refused by `bench gate`.
    /// Absent from a plan written before it, where it reads as the
    /// constant.
    #[serde(default = "min_pass_default")]
    pub min_pass_secs: f64,
    /// The most a mix makes its operations for, in seconds, where the run
    /// sets a limit (`cut`, `--pass-limit`): none for a row of the series.
    /// Every arm's mixes stop past it, and the row names each it cut
    /// (`Row::cut`) and records the limit. Never under `min_pass_secs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass_limit_secs: Option<f64>,
}

/// The least a timed pass lasts, in seconds: a pass makes its count and
/// then goes on with the same operations until it has lasted this long
/// (`stretch`), and `bench gate` refuses a row with a pass that did not
/// (`bench/DESIGN.md`, "The minimum pass"). A tenth of a second, because
/// that is where the banked rows stop gaining from length: over the 107
/// quick rows banked when it was chosen, a cell's slowest rep over its
/// median, binned by how long the pass lasted, fell from 3.4-4.5x at the
/// ninety-ninth percentile and 1.6-1.7x at the ninetieth for passes under
/// ten milliseconds to 2.0x and 1.4x at a tenth of a second, and stayed
/// there out to three seconds.
pub const MIN_PASS_SECS: f64 = 0.1;

/// The directory under the runs directory a row made under a limit on a
/// pass's length goes to (`Plan::pass_limit_secs`), beside `<scale>/` and
/// never in it: no row of the series.
pub const LIMITED_DIR: &str = "limited";

fn min_pass_default() -> f64 {
    MIN_PASS_SECS
}

/// How many more operations a pass that has made `made` in `secs` makes
/// before it reads the clock again, under a minimum of `min` seconds: none
/// once it has lasted the minimum, and otherwise half of what is left at
/// its own rate so far, at least one. Half, so that the pass closes on the
/// minimum from below in a few readings of the clock, where a whole
/// estimate overshoots by however much its later operations run slower
/// than its first.
pub fn more_ops(made: u64, secs: f64, min: f64) -> u64 {
    if secs >= min {
        return 0;
    }
    if made == 0 || secs <= 0.0 {
        return 1;
    }
    let half = (min - secs) / 2.0 * made as f64 / secs;
    (half.ceil() as u64).clamp(1, 1 << 40)
}

/// The clock a timed pass reads around its operations, counted a thread in
/// this library's tests: a pass whose cell is a rate reads it at its ends
/// and never beside an operation, where the clock's own cost would be in
/// the rate.
#[inline(always)]
pub(crate) fn now() -> Instant {
    #[cfg(test)]
    CLOCK_READS.with(|c| c.set(c.get() + 1));
    Instant::now()
}

#[cfg(test)]
thread_local! {
    /// How many times this thread has read the clock through `now`.
    pub(crate) static CLOCK_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// How many phases this thread has begun to count the CPU of.
    static CPU_STARTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A timed pass's operations from `start`: `count` of them, and then, while
/// it has lasted less than `min` seconds, more of the same until it has.
/// `step(from, n)` makes operations `from..from + n`, drawing on from where
/// the operations before it stopped, so the operations past the count are
/// the count's own kind and distribution. The clock is read only once the
/// count is made, and then once a chunk (`more_ops`), never inside one.
/// The operations made.
pub fn stretch(
    start: Instant,
    count: u64,
    min: f64,
    mut step: impl FnMut(u64, u64) -> Result<(), String>,
) -> Result<u64, String> {
    step(0, count)?;
    let mut made = count;
    loop {
        let more = more_ops(made, start.elapsed().as_secs_f64(), min);
        let more = match more {
            0 if crate::duet::made() => return Ok(made),
            // The other side of a duet is still at its pass: a hundredth
            // more, which the rate counts as it counts the rest.
            0 => (made / 100).max(1),
            n => n,
        };
        step(made, more)?;
        made += more;
    }
}

impl Plan {
    /// `cpus` is the machine's core count as the class records it.
    pub fn new(scale: Scale, arms: Vec<String>, top: u64, cpus: usize) -> Plan {
        Plan {
            scale,
            arms,
            top,
            bottom: 0,
            reps: scale.reps(),
            value_size: VALUE_SIZE,
            batch: BATCH,
            scan_len: 100,
            threads: thread_counts(cpus),
            ops_div: match scale {
                Scale::Ooc => OOC_OPS_DIV,
                Scale::Quick | Scale::Full => 1,
            },
            compress: COMPRESS,
            keys: KeyShape::Numbered,
            ratio_div: false,
            bound: None,
            // The recovery workloads are the in-core scales' until a
            // bounded row is taken with them on purpose: each loads two
            // stores more a rep, and a bounded roster's hours are counted.
            passes: Passes::of(scale),
            fresh_process: scale == Scale::Ooc,
            min_pass_secs: MIN_PASS_SECS,
            pass_limit_secs: None,
        }
    }

    /// The keys of a store loaded with `size` of them under this plan.
    pub fn keymap(&self, size: u64) -> KeyMap {
        KeyMap::new(self.keys, size)
    }

    /// `n` operations under `ops_div`: `n` itself at a divisor of one,
    /// and otherwise the quotient rounded up, floored at a thousand so
    /// no divided pass is shorter than a thread hand-off is noisy, and
    /// never more than `n`.
    pub fn divided(&self, n: u64) -> u64 {
        if self.ops_div <= 1 {
            n
        } else {
            n.div_ceil(self.ops_div).max(1_000).min(n)
        }
    }

    /// The bound's limit, as read back, or none.
    pub fn bound_bytes(&self) -> Option<u64> {
        self.bound.as_ref().map(Bound::limit)
    }

    /// The ratio of a store of `size` keys' records to the bound, or none
    /// unbounded.
    pub fn store_to_bound(&self, size: u64) -> Option<f64> {
        let bound = self.bound_bytes()?;
        Some(size as f64 * (self.keys.key_len() + self.value_size) as f64 / bound as f64)
    }

    /// The plan a pass at `size` keys runs under: this one, but where the
    /// divisor follows the ratio (`ratio_div`), with `ops_div` the base
    /// times the store's ratio to the bound, rounded up and never below
    /// the base: ten at a store the bound holds or nearly, a hundred at
    /// ten times it. Every arm of a rung takes the same divisor, which the
    /// row's audit records beside the ratio (`OnePass::ops_div`).
    pub fn at_rung(&self, size: u64) -> Plan {
        let mut p = self.clone();
        if let (true, Some(ratio)) = (self.ratio_div, self.store_to_bound(size)) {
            p.ops_div = rung_div(self.ops_div, ratio);
            p.ratio_div = false;
        }
        p
    }
}

/// A rung's divisor from the base and its store's ratio to the bound:
/// `ceil(base × ratio)`, and the base itself for a store the bound holds.
pub fn rung_div(base: u64, ratio: f64) -> u64 {
    ((base as f64 * ratio.max(1.0)).ceil() as u64).max(base)
}

/// What the liar build (feature `liar`) reports of an engine arm against
/// what it measured: every rate a tenth slower and every latency a tenth
/// longer. The pairing gate's red input (`bench/scripts/pair-gate.sh
/// --red`), made in the harness, so that the engine reads nothing of it.
pub const LIAR_SCALE: f64 = 0.9;

/// A quantity as the build reports it: as measured, and in the liar build
/// an engine arm's rates a tenth slower and its latencies a tenth longer
/// (`LIAR_SCALE`); a comparator's and a floor's are as measured in either,
/// being the control no change reaches. The one place the liar lies, for
/// `ab`'s tables (`reported`) and a row's samples (`Samples::push`) alike.
pub fn lied(arm: &str, quantity: &str, v: f64) -> f64 {
    if !cfg!(feature = "liar") || gate::is_comparator(arm) || arm == FLOOR_ARM {
        return v;
    }
    let rate = quantity.ends_with("_per_s") || quantity.contains("_per_s_");
    let latency = quantity.ends_with("_us") || quantity.ends_with("_ms");
    if rate {
        v * LIAR_SCALE
    } else if latency {
        v / LIAR_SCALE
    } else {
        v
    }
}

/// A pass's quantities as `ab` pairs them (`lied`).
fn reported(arm: &str, flat: Vec<(String, f64)>) -> Vec<(String, f64)> {
    flat.into_iter()
        .map(|(name, v)| {
            let q = name.split_once(' ').map_or(name.as_str(), |(_, q)| q);
            let v = lied(arm, q, v);
            (name, v)
        })
        .collect()
}

/// The commits the rewrite beside the reads makes at least, where the
/// store holds that many batches (`beside_rewrite`): its p99.9 is then of a
/// thousand commits and not the slowest of a few, and a divided count of
/// updates (`Plan::divided`) binds only above it.
pub const BESIDE_COMMITS: u64 = 1_000;

/// The mixes in YCSB's core proportions, not its key distributions nor its
/// commits, a hundred writes each (`MIX_BATCH`; `ycsb` has YCSB's own):
/// (letter, read %, update %, insert %, scan %, read-modify-write %, key
/// distribution). Theta 0.99 for the Zipfian, as in YCSB. This family's
/// Zipfian is over the key space itself, so its hot keys are the lowest
/// keys, contiguous, and D's reads are uniform over the loaded keys; it is
/// the family every row so far carries, and it does not change. `MIX100S`
/// is the family with YCSB's own distributions.
const MIX100: [(char, u32, u32, u32, u32, u32, KeyDist); 6] = [
    ('A', 50, 50, 0, 0, 0, KeyDist::Zipfian),
    ('B', 95, 5, 0, 0, 0, KeyDist::Zipfian),
    ('C', 100, 0, 0, 0, 0, KeyDist::Zipfian),
    ('D', 95, 0, 5, 0, 0, KeyDist::Uniform),
    ('E', 0, 0, 5, 95, 0, KeyDist::Zipfian),
    ('F', 50, 0, 0, 0, 50, KeyDist::Zipfian),
];
/// The same six mixes with YCSB's key distributions, the workloads
/// `mix100s-A..F`: the scrambled Zipfian for A, B, C, E and F, whose hot
/// keys are spread over the space (`KeyDist::Scrambled`), and the latest
/// distribution for D, whose reads are skewed to the newest inserts over a
/// count that grows as they commit (`KeyDist::Latest`). The family runs
/// after `scan-mixed`, on the store the first family leaves, so every
/// quantity before it is of the store it was of before the family existed.
pub(crate) const MIX100S: [(char, u32, u32, u32, u32, u32, KeyDist); 6] = [
    ('A', 50, 50, 0, 0, 0, KeyDist::Scrambled),
    ('B', 95, 5, 0, 0, 0, KeyDist::Scrambled),
    ('C', 100, 0, 0, 0, 0, KeyDist::Scrambled),
    ('D', 95, 0, 5, 0, 0, KeyDist::Latest),
    ('E', 0, 0, 5, 95, 0, KeyDist::Scrambled),
    ('F', 50, 0, 0, 0, 50, KeyDist::Scrambled),
];
/// The order the six run in on one store: the read-only mix first, on the
/// store as loaded, and the two that insert last, so no earlier workload
/// reads a store another has grown.
const MIX_ORDER: [char; 6] = ['C', 'B', 'A', 'F', 'D', 'E'];
/// The salt on the second family's key seeds; the first family's seeds are
/// the ones every row so far drew with, unsalted.
pub(crate) const MIX100S_SEED_SALT: u64 = 0x5300;
/// The updates a mix commits at once, the threaded mixes' a thread's, and
/// a read-modify-write's that stages its puts (`SupdbWriter::rmw`).
pub(crate) const MIX_BATCH: usize = 100;
pub const MIX_SCAN: usize = 50;

/// What each operation of a threaded mix is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThreadedMix {
    /// Half point reads and half updates, YCSB's A.
    HalfUpdates,
    /// Every operation a read-modify-write: the key's value read and then
    /// replaced.
    Rmw,
}

/// The threaded mixes, the workloads `threads-A`, `threads-A-uniform`,
/// `threads-RMW` and `threads-RMW-uniform`: point gets and puts from
/// several threads at once, which no other workload here has -- the
/// threaded passes read with the writer idle, and the mixes write from
/// one thread. They are two of the four workloads of FASTER's own benchmark
/// (`cc/benchmark-dir`: 50:50 reads and upserts, and 100% read-modify-
/// write), each under YCSB's Zipfian (`KeyDist::Scrambled`) and uniform,
/// as that benchmark's key files are. Every key is one the load wrote:
/// the mixes update and never insert, so the store they leave holds what
/// it held.
///
/// They run on a store of their own, loaded in key order and synced, each
/// on one thread and then on each count of `Plan::threads`,
/// `Plan::divided(size)` operations a thread, as the threaded reads run:
/// the quantities `ops_per_s_1t`, `ops_per_s_2t` and so on. In table
/// order on the store the one before leaves, so a cell is that workload at
/// that point of the sequence for every engine alike, and a rate's growth
/// from one count to the next carries the store's history as well as the
/// threads: an engine that pays more for a key's first update than for its
/// later ones pays most of it in the first cells.
const THREADED: [(&str, ThreadedMix, KeyDist); 4] = [
    ("A", ThreadedMix::HalfUpdates, KeyDist::Scrambled),
    ("A-uniform", ThreadedMix::HalfUpdates, KeyDist::Uniform),
    ("RMW", ThreadedMix::Rmw, KeyDist::Scrambled),
    ("RMW-uniform", ThreadedMix::Rmw, KeyDist::Uniform),
];
const THREADED_MIX_SEED: u64 = 0x7417;

/// The threaded mixes' workloads by name, for the test of the figures'
/// words.
#[cfg(test)]
pub(crate) fn threaded_workloads() -> Vec<String> {
    THREADED
        .iter()
        .map(|(name, _, _)| format!("threads-{name}"))
        .collect()
}

/// The seeds the read and scan passes draw their keys with, named once
/// since `replay_row` draws the same keys for a model of a store.
const READ_SEED: u64 = 7;
/// The draws of the reads a duet's side makes ahead of the read pass's clock
/// (`read_phase_w`).
const READ_LEAD_SEED: u64 = 0x1EAD;
/// The fewest of them. Over a store of a hundred thousand keys as many reads
/// as the pass makes left part of what the loads did to the cache.
const READ_LEAD: u64 = 400_000;
/// The draws of the pass that times each read (`read_latency_w`).
const READ_LATENCY_SEED: u64 = 0x7A11;
/// The workload a point read's latency is under, apart from the rate's.
pub const READ_LATENCY: &str = "read-latency";
/// The reads a latency pass times at most, unless they fall short of the
/// minimum: ten thousand samples past the p99.
pub(crate) const LATENCY_READS: u64 = 1_000_000;
/// The suffix of a rate one thread took with no clock read between its
/// operations: a rate under no suffix on the same workload is a banked
/// row's, whose window held two reads of the clock an operation.
pub const ONE_THREAD: &str = "_1t";
const SCAN_SEED: u64 = 11;
const READ_THREADED_SEED: u64 = 0x7EAD;
const SCAN_THREADED_SEED: u64 = 0x5CA0;
const SCAN_MIXED_SEED: u64 = 0x5CA1;

/// A workload's operation count at a rung: a sixth of the keys, so the six
/// mixes together cost about one read pass.
pub(crate) fn mix_ops_of(size: u64) -> u64 {
    (size / 6).max(1_000)
}

/// How much of the store has been written again before the scans at each
/// point of the lag sweep, as a percentage of its keys, none of them twice
/// (`lag_sweep`). Zero is the drained store and a hundred is every key; no
/// point syncs, and what an engine merges meanwhile is its own. The points are fractions
/// rather than counts so a quantity means the same thing at every rung.
const LAG_PCT: [u64; 4] = [0, 1, 10, 100];

/// Minor page faults so far of every thread of this process named `comm`,
/// from `/proc/self/task/*/stat`: the eighth field after the comm's closing
/// parenthesis. Zero for a name no thread has.
pub fn minflt_of(comm: &str) -> u64 {
    let Ok(rd) = std::fs::read_dir("/proc/self/task") else {
        return 0;
    };
    let mut total = 0u64;
    for e in rd.flatten() {
        let p = e.path();
        if std::fs::read_to_string(p.join("comm"))
            .unwrap_or_default()
            .trim()
            != comm
        {
            continue;
        }
        if let Ok(stat) = std::fs::read_to_string(p.join("stat")) {
            total += stat_minflt(&stat);
        }
    }
    total
}

/// Every thread of this process by tid: its name, and from
/// `/proc/self/task/*/schedstat` its nanoseconds on a CPU, its nanoseconds
/// waiting on a run queue and its timeslices so far. Two readings around
/// a pass give what every thread the engine runs beside the pass's own
/// cost it: a thread that ran took a core the readers had, and one that
/// waited was contending for one.
pub fn sched_of_tasks() -> Vec<(u32, String, u64, u64, u64)> {
    let Ok(rd) = std::fs::read_dir("/proc/self/task") else {
        return Vec::new();
    };
    let mut v = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        let Some(tid) = p.file_name().and_then(|n| n.to_str()?.parse().ok()) else {
            continue;
        };
        let comm = std::fs::read_to_string(p.join("comm"))
            .unwrap_or_default()
            .trim()
            .to_string();
        let Ok(st) = std::fs::read_to_string(p.join("schedstat")) else {
            continue;
        };
        let mut f = st.split_whitespace().map(|x| x.parse::<u64>().unwrap_or(0));
        let (run, wait, slices) = (
            f.next().unwrap_or(0),
            f.next().unwrap_or(0),
            f.next().unwrap_or(0),
        );
        v.push((tid, comm, run, wait, slices));
    }
    v
}

/// Microseconds of CPU the calling thread has used.
pub fn thread_cpu_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a clock read into a timespec on the stack.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

/// Microseconds of CPU every thread of the process has used.
pub fn process_cpu_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a clock read into a timespec on the stack.
    unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
    ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
}

/// This thread's voluntary and involuntary context switches so far, from
/// `/proc/thread-self/status`: the second says how often it was taken off
/// its core with work left, which a pass slower than its CPU is read by.
pub fn thread_switches() -> (u64, u64) {
    let status = std::fs::read_to_string("/proc/thread-self/status").unwrap_or_default();
    let field = |k: &str| -> u64 {
        status
            .lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    (
        field("voluntary_ctxt_switches:"),
        field("nonvoluntary_ctxt_switches:"),
    )
}

/// Major faults so far of this process's threads named `comm`, and of this
/// thread: `[upkeep, segment work, this thread]` for the lag sweep's
/// `lagmajflt` line. A thread that has ended took its count with it, so
/// the two named are the store's long-lived ones and a job's thread, a
/// seal's or a merge's, is in neither.
pub fn lag_majflt() -> [u64; 3] {
    let of = |comm: &str| -> u64 {
        let Ok(rd) = std::fs::read_dir("/proc/self/task") else {
            return 0;
        };
        let mut total = 0u64;
        for e in rd.flatten() {
            let p = e.path();
            if std::fs::read_to_string(p.join("comm"))
                .unwrap_or_default()
                .trim()
                != comm
            {
                continue;
            }
            if let Ok(stat) = std::fs::read_to_string(p.join("stat")) {
                total += stat_majflt(&stat).unwrap_or(0);
            }
        }
        total
    };
    [
        of("supdb-upkeep"),
        of("supdb-maint"),
        majflt_self().unwrap_or(0),
    ]
}

pub fn minflt_self() -> u64 {
    std::fs::read_to_string("/proc/thread-self/stat").map_or(0, |s| stat_minflt(&s))
}

fn stat_minflt(stat: &str) -> u64 {
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(7).and_then(|v| v.parse().ok()))
        .unwrap_or(0)
}

/// `MemFree` from `/proc/meminfo`, in megabytes: what the guest has not
/// handed back to its host through the balloon is what a fresh page costs
/// a guest fault rather than a host one.
pub fn mem_free_mb() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| {
            m.lines().find(|l| l.starts_with("MemFree:")).and_then(|l| {
                l.split_whitespace()
                    .nth(1)
                    .and_then(|v| v.parse::<u64>().ok())
            })
        })
        .map_or(0, |kb| kb / 1024)
}

/// A phase's edge stamped on stderr in `CLOCK_MONOTONIC` seconds under
/// `SUPDB_LAG_MARK`, as `lag_mark` stamps a lag point's: what a profile
/// of the load is cut to, by thread.
pub fn phase_mark(arm: &str, phase: &str, edge: &str) {
    // Not a phase a run makes again until its time is up: the two sides of
    // a duet make it a different number of times. A load they make as many
    // times (`repeat_until_min`).
    if edge == "start" && !["rewarm", COLD_WORKLOAD].contains(&phase) {
        crate::duet::meet();
    }
    if std::env::var_os("SUPDB_LAG_MARK").is_none() {
        return;
    }
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a clock read into a timespec on the stack.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    eprintln!(
        "phasemark {arm} {phase} {edge} {}.{:09}",
        ts.tv_sec, ts.tv_nsec
    );
}

/// One line of the store's counters around a timed stretch, as deltas
/// of `e.counters()` read before and after it: the scans' phases before
/// their walk, the threads' time, the blocks built and the forms copied,
/// the snapshots and the walks by form, the store's shape after, and the
/// compact form's reads, decodes, scan walks and groups, memo hits and
/// misses and prefetch asks over the window, so that a mix's cost under
/// the form is read beside its time by kind, and the upkeep thread's pass
/// by its steps (`Stats::pass_us`), the fills and the fills cut for the
/// writer, so that a scan's wait for the pass in flight is read against
/// the step it waited out, and the fills left for a later pass beside the
/// passes that were due by one alone (`Db::fill_deferred`,
/// `Db::fill_owed_due`), and the stride form's reads, first-touch checks,
/// cursor values and builds over the window beside the stride files the
/// store holds after it (`zs`), so that a stride arm's cell is read by the
/// form that served it, and the writer's point reads by the path that
/// answered them, with the ones a tombstone in the live table's chain ended
/// (`gets`), and the merges landed beside the partitions they rewrote over
/// the same keys (`keyseqs`, `Options::identity_by_keys`) with the settle's
/// patches of a copy at a rank and by a search (`patches`) and the copies
/// packed into one stream and unpacked again (`packs`), and the partitions'
/// heads the process holds, with those copied under the raw gate at the
/// group's limit (`heads`, totals). The lag sweep prints one a point (`SUPDB_LAG_COUNTERS`) and
/// the mixes one a mix (`SUPDB_MIX_COUNTERS`).
fn counters_line(
    tag: &str,
    arm: &str,
    point: &str,
    (flt_up, flt_main): (u64, u64),
    (burst_ms, pass_ms): (f64, f64),
    c0: &[(&str, f64)],
    c1: &[(&str, f64)],
) {
    let get = |c: &[(&str, f64)], n: &str| c.iter().find(|(k, _)| *k == n).map_or(0.0, |(_, v)| *v);
    let d = |n: &str| get(c1, n) - get(c0, n);
    eprintln!(
        "{tag} {arm} {point} flt up {flt_up} main {flt_main} memfree_mb {} burst_ms {burst_ms:.1} pass_ms {pass_ms:.1} | ph take {:.2} sync {:.2} settle {:.2} snap {:.2} ahead {:.2} install {:.2} | thread {:.1}ms/{:.0}p holds {:.0}/{:.1}ms maint {:.1}ms | built up {:.0} eng {:.0} rd {:.0} cloned {:.0} | snaps {:.0} refr {:.0} stood {:.0} | walks {:.0}/{:.0}/{:.0} starts {:.0}/{:.0} | pieces {:.0} unsealed {:.0} handles-scans {:.0} | z reads {:.0} dec {:.0} scans {:.0} groups {:.0} memo {:.0}/{:.0} pf {:.0} | steps settle {:.1} snap {:.1} fillwalk {:.1} fillbuild {:.1} ms fills {:.0} cuts {:.0} left {:.0} owed {:.0} | zs reads {:.0} checks {:.0} cursor {:.0} builds {:.0} files {:.0} | gets lone {:.0} layers {:.0} placed {:.0} live {:.0} | merges {:.0} keyseqs {:.0} patches {:.0}/{:.0} packs {:.0}/{:.0} heads {:.0}/{:.0}",
        mem_free_mb(),
        d("scan_take_us") / 1e3,
        d("scan_sync_us") / 1e3,
        d("scan_settle_us") / 1e3,
        d("scan_snap_us") / 1e3,
        d("scan_ahead_us") / 1e3,
        d("scan_install_us") / 1e3,
        d("upkeep_cpu_us") / 1e3,
        d("upkeep_passes"),
        d("upkeep_holds"),
        d("upkeep_hold_us") / 1e3,
        d("maint_cpu_us") / 1e3,
        d("blk_by_upkeep"),
        d("blk_by_engine"),
        d("blk_by_reader"),
        d("forms_cloned"),
        d("snapshot_builds"),
        d("snapshot_refreshes"),
        d("snapshots_stood"),
        d("walk_copy"),
        d("walk_sparse"),
        d("walk_other"),
        d("start_at_rank"),
        d("start_search"),
        get(c1, "pieces"),
        get(c1, "unsealed_keys"),
        d("rd_scans"),
        d("zpage_reads"),
        d("zpage_decodes"),
        d("zpage_scans"),
        d("zpage_scan_groups"),
        d("zpage_memo_hits"),
        d("zpage_memo_misses"),
        d("zpage_prefetches"),
        d("pass_settle_us") / 1e3,
        d("pass_snap_us") / 1e3,
        d("pass_fillwalk_us") / 1e3,
        d("pass_fillbuild_us") / 1e3,
        d("fill_passes"),
        d("fill_cuts"),
        d("fill_deferred"),
        d("fill_owed_due"),
        d("zpage_stride_reads"),
        d("zpage_stride_page_checks"),
        d("zpage_stride_cursor_reads"),
        d("zpage_stride_builds"),
        get(c1, "zpage_stride_files_at_end"),
        d("reads_lone"),
        d("reads_layers"),
        d("reads_placed"),
        d("reads_live_ended"),
        d("merges_landed"),
        d("keyseqs_kept"),
        d("patch_at_rank"),
        d("patch_search"),
        d("copies_packed"),
        d("copies_unpacked"),
        get(c1, "heads_owned"),
        get(c1, "heads_past_fill")
    );
    // The process's memory beside the structures that count their own: the
    // resident bytes, what the allocator has handed out and what it holds
    // free (`inuse`, `free`, and `mmapped` for the chunks it mapped),
    // the engine's own mapped blocks (`mapped`,
    // anonymous bytes the allocator knows nothing of), and the writer's
    // tables and the published forms by their counts. The gap between the resident bytes and the sum of the
    // structures is slack, retention and everything uncounted, which the
    // lag sweep's peak is made of under a memory bound.
    // The cache a store under a cipher reads through, over the window: the
    // chunks decrypted and the megabytes given back in it, the reads that
    // waited for a crowded cache, and what it held at the window's end
    // beside the most it has held. Printed for the arms that have one.
    if get(c1, "cipher_peak") > 0.0 {
        eprintln!(
            "{tag}cipher {arm} {point} fills {:.0} evicted_units {:.0} dropped_mb {:.0} rescues {:.0} waits {:.0} breaths {:.0} evictor passes {:.0} waited_ms {:.1} longest_ever_ms {:.1} held_mb {:.0} peak_mb {:.0}",
            d("cipher_fills"),
            d("cipher_evicted_units"),
            d("cipher_dropped_bytes") / (1u64 << 20) as f64,
            d("cipher_rescues"),
            d("cipher_waits"),
            d("cipher_breaths"),
            d("cipher_evictor_passes"),
            d("cipher_evictor_waited_us") / 1e3,
            get(c1, "cipher_evictor_longest_wait_us") / 1e3,
            get(c1, "cipher_held_at_end") / (1u64 << 20) as f64,
            get(c1, "cipher_peak") / (1u64 << 20) as f64,
        );
    }
    if tag == "lagcounters" {
        // SAFETY: mallinfo2 reads the allocator's own totals.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let mi = unsafe { libc::mallinfo2() };
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let (inuse, free, mapped) = (mi.uordblks as u64, mi.fordblks as u64, mi.hblkhd as u64);
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        let (inuse, free, mapped) = (0u64, 0u64, 0u64);
        let mb = |b: u64| b / (1 << 20);
        eprintln!(
            "lagmem {arm} {point} anon_mb {} rss_mb {} inuse_mb {} free_mb {} mmapped_mb {} mapped_mb {} cache_mb {} forms_mb {}",
            anon_resident_bytes().map_or(0, mb),
            resident_bytes().map_or(0, mb),
            mb(inuse),
            mb(free),
            mb(mapped),
            mb(supdb::Db::mapped_bytes() as u64),
            mb(get(c1, "cache_bytes_at_end") as u64),
            mb(get(c1, "form_bytes_at_end") as u64),
        );
    }
    // The forms' events over the window, by name, for a decomposition of
    // who built what beside whom.
    if std::env::var_os("SUPDB_MIX_EVENTS").is_some() {
        let names = [
            "table_drops",
            "ahead_starts",
            "ahead_stops",
            "ahead_installed",
            "settle_notable",
            "fill_dense",
            "fill_fresh",
            "ahead_skip_held",
            "ahead_skip_overlay",
            "ahead_built",
            "install_gen_drop",
            "install_slot_skip",
            "fill_from_form",
            "convert_total_us",
            "pass_settle_us",
            "pass_snap_us",
            "pass_fillwalk_us",
            "pass_fillbuild_us",
            "fill_walked",
            "fill_passes",
            "fill_cuts",
            "ahead_skip_cold",
            "upkeep_skipped",
            "upkeep_passes",
            "forms_rebased",
            "forms_recut",
            "deltas_recut",
            "settle_built",
            "settle_shed",
            "settle_sheds_declined",
            "forms_cloned",
            "form_takes",
            "snapshot_builds",
            "snapshots_stood",
            "snapshot_extends",
            "canon_tried",
            "canon_hit",
            // The compact form's, for a mix read through it: what a scan
            // of the Zipfian head opens and decodes, and what the memo
            // answers.
            "zpage_reads",
            "zpage_scans",
            "zpage_scan_groups",
            "zpage_decodes",
            "zpage_memo_hits",
            "zpage_memo_misses",
            // The point reads through it: groups decoded only as far as
            // their key, the bytes decoded of the bytes they hold, groups
            // the memo took at a second touch, and reads the key table
            // sent to their record.
            "zpage_point_parts",
            "zpage_point_part_bytes",
            "zpage_point_part_of",
            "zpage_point_admits",
            "zpage_point_key_hits",
            // The walks' own decodes, and of them the groups decoded only
            // as far as the walk read, with the bytes decoded of the bytes
            // they hold.
            "zpage_walk_owned",
            "zpage_walk_parts",
            "zpage_walk_part_bytes",
            "zpage_walk_part_of",
            "zpage_prefetches",
            "zpage_nopage_scans",
            "zpage_raw_scans",
            // The stride form's: the reads a stride file answered, the
            // value pages checked at their first touch, the values the
            // cursor's stride position handed the block cache and the
            // merge path, the stride files built, and the builds that
            // found a partition does not qualify, by reason.
            "zpage_stride_reads",
            "zpage_stride_page_checks",
            "zpage_stride_cursor_reads",
            "zpage_stride_builds",
            "zpage_stride_no_not_shaped",
            "zpage_stride_no_holes",
            "zpage_stride_no_not_one_value",
            "zpage_stride_no_width",
            "zpage_stride_no_tomb",
            "zpage_stride_no_block_backed",
            "zpage_stride_no_small",
            "zpage_stride_no_self_check",
            // The writer's settles over the mix: runs, keys, the blocks
            // the keys grouped into, and the keys filed with their cut
            // unresolved against those resolved by a seek
            // (`Db::settle_density`, `Db::lazy_cuts`).
            "settle_runs",
            // The commits that filed nothing, by why: the forms given
            // up, far from the scans, no room to build, nothing due
            // (`Db::settle_refusals`).
            "settle_off",
            "settle_far",
            "settle_noroom",
            "settle_notdue",
            "settle_keys",
            "settle_blocks",
            "lazy_cuts_filed",
            "lazy_cuts_resolved",
            "seeks_planned",
            "patch_asks",
            // Partitions' ordered-index heads copied into the process's
            // own memory over the window, and copies given back
            // (`Db::heads_owned_counts`).
            "heads_owned",
            "heads_disowned",
            "builds_copy",
            "builds_sparse",
            "builds_wide",
            "builds_clean",
            "recopies",
            "wide_walks",
            "wal_ahead_writes",
            "wal_ahead_wait_us",
            "sheds",
            // The merges the mix planned and landed, for a policy that
            // chains them through writes (`Options::merge_chains_writes`).
            "merge_plans",
            "merges_landed",
            // Of the partitions the merges wrote, those that hold the keys
            // of the partition they rewrote and no others, whose copies
            // keep their ranks (`Options::identity_by_keys`).
            "keyseqs_kept",
            // The writer's block forms given up for the merge path and
            // taken back, and of the times taken back, those at a commit
            // for a reading of the scans gone stale
            // (`Db::forms_off_counts`, `Db::forms_off_stale_exits`).
            "forms_off_entries",
            "forms_off_exits",
            "forms_off_stale",
        ];
        let ev: Vec<String> = names.iter().map(|n| format!("{n} {:.0}", d(n))).collect();
        eprintln!("{tag}-events {arm} {point} {}", ev.join(" | "));
    }
}

/// The machine's TLB shootdowns and function-call interrupts so far, every
/// CPU's together, from `/proc/interrupts` (the `TLB` and `CAL` rows): what
/// a pass's window of them says other threads' unmaps and advice cost the
/// scanning thread in interrupts, which no fault count and no CPU clock
/// shows. Zeros where the file or a row cannot be read.
pub fn irq_counts() -> [u64; 2] {
    let Ok(text) = std::fs::read_to_string("/proc/interrupts") else {
        return [0; 2];
    };
    let row = |name: &str| -> u64 {
        text.lines()
            .find(|l| l.trim_start().starts_with(name))
            .map(|l| {
                l.split_whitespace()
                    .skip(1)
                    .map_while(|f| f.parse::<u64>().ok())
                    .sum()
            })
            .unwrap_or(0)
    };
    [row("TLB:"), row("CAL:")]
}

/// `SUPDB_LAG_SQUEEZE_MB`'s megabytes, where it is set to a number.
fn lag_squeeze_mb() -> Option<u64> {
    std::env::var("SUPDB_LAG_SQUEEZE_MB").ok()?.parse().ok()
}

/// Every page of every file under `dir` that the page cache holds, read
/// once through a mapping made here: the files, the pages read and the
/// pages the cache did not hold, which are left where they are -- a touch
/// of one would be a read from the device, and the probe is of the pages
/// already back. `mincore` says which, and nothing is faulted in to ask.
fn touch_resident(dir: &Path) -> (u64, u64, u64) {
    let (mut files, mut touched, mut absent) = (0u64, 0u64, 0u64);
    let page = 4096usize;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, 0, 0);
    };
    let mut sum = 0u64;
    for ent in rd.flatten() {
        let path = ent.path();
        if path.is_dir() {
            let (f, t, a) = touch_resident(&path);
            files += f;
            touched += t;
            absent += a;
            continue;
        }
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        let len = file.metadata().map(|m| m.len() as usize).unwrap_or(0);
        if len == 0 {
            continue;
        }
        use std::os::unix::io::AsRawFd as _;
        // SAFETY: a private read-only mapping of a file this process holds
        // open, checked for failure, read only inside its length and
        // unmapped before the file closes.
        unsafe {
            let p = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            );
            if p == libc::MAP_FAILED {
                continue;
            }
            let pages = len.div_ceil(page);
            let mut vec = vec![0u8; pages];
            // The vector's element is the platform's: an unsigned byte on
            // Linux and a `c_char` on macOS, so the pointer is cast, as
            // the engine's own calls cast it.
            if libc::mincore(p, len, vec.as_mut_ptr().cast()) == 0 {
                files += 1;
                for (i, v) in vec.iter().enumerate() {
                    if v & 1 == 0 {
                        absent += 1;
                        continue;
                    }
                    sum += u64::from(std::ptr::read_volatile((p as *const u8).add(i * page)));
                    touched += 1;
                }
            }
            libc::munmap(p, len);
        }
    }
    std::hint::black_box(sum);
    (files, touched, absent)
}

/// `SUPDB_LAG_TOUCH`'s line for a point: what `touch_resident` read and
/// how long it took, the price of a page being the line's own quotient.
fn lag_touch(arm: &str, pct: u64, dir: &Path) {
    let t = Instant::now();
    let (files, touched, absent) = touch_resident(dir);
    let ms = t.elapsed().as_secs_f64() * 1e3;
    eprintln!(
        "lagtouch {arm} {pct} files {files} pages {touched} absent {absent} ms {ms:.1} us_per_page {:.3}",
        if touched > 0 { ms * 1e3 / touched as f64 } else { 0.0 }
    );
}

/// With `SUPDB_LAG_MARK` set, the monotonic clock at a lag pass's edges on
/// stderr, so a profile of the whole process can be cut to the pass:
/// `perf record -k CLOCK_MONOTONIC`, then the times `perf script` prints
/// against these. The pass itself is timed by `Instant` as before; this
/// adds two clock reads outside it.
pub fn lag_mark(arm: &str, pct: u64, edge: &str) {
    if edge == "start" {
        crate::duet::meet();
    }
    if std::env::var_os("SUPDB_LAG_MARK").is_none() {
        return;
    }
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a clock read into a timespec on the stack.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    eprintln!("lagmark {arm} {pct} {edge} {}.{:09}", ts.tv_sec, ts.tv_nsec);
}

/// What a millisecond of a lag point's scans weighs against one of its
/// burst in `bench ab`'s decision quantity for the sweep: the store is
/// read-optimized, and its owner weights read time twice. It is printed
/// beside the two rates it is made of and gates nothing.
const READ_WEIGHT: f64 = 2.0;

/// The scan floor's file: the top rung's bytes, capped, so `full` on a
/// large machine does not spend its disk on a file that is not a store.
const SCAN_FLOOR_CAP: u64 = 4 << 30;
const WAL_FLOOR_BATCHES: u64 = 100;

/// The memory floor's buffer and how many dependent loads it makes. The
/// buffer is past every L2 this suite runs on and small enough to cost
/// milliseconds; the chase length is what makes the figure a rate rather
/// than one sample of a latency.
const MEM_FLOOR_BYTES: usize = 64 << 20;
const MEM_FLOOR_CHASES: usize = 1 << 20;

/// The fresh-page floor's sample: how many pages of a fresh anonymous
/// mapping one sample first-touches, in the system's page size. A
/// thousand is a millisecond where the guest backs the pages and five to
/// fifteen where its host has to, enough to time either, and a few
/// megabytes beside the pool of recently freed pages it draws from --
/// the pool the next pass's load draws from too, so the sample takes
/// little of it and keeps what it took (`FreshPages`).
const PAGE_FLOOR_PAGES: usize = 1024;

/// The pool a pass's store loads into, primed before the store opens
/// (`prime_fresh_pool`): bytes per key of the rung, between a floor and a
/// cap. The largest fresh footprint a load on the quick ladder takes is
/// about 340 bytes a key -- RocksDB's forty-two megabytes of memtable
/// and its files at three hundred thousand keys, or the supdb arms'
/// shuffled load -- so 512 covers every arm with margin; a load at the
/// full scale is gigabytes, which no prime covers, and the cap says so.
const PRIME_BYTES_PER_KEY: u64 = 512;
const PRIME_MIN_BYTES: u64 = 16 << 20;
const PRIME_MAX_BYTES: u64 = 512 << 20;

type Key = (String, Option<u64>, String, String); // workload, size, arm, quantity

struct Samples {
    map: BTreeMap<Key, (Guarantee, String, Vec<f64>)>,
}

impl Samples {
    fn new() -> Samples {
        Samples {
            map: BTreeMap::new(),
        }
    }

    /// The samples as a row holds them, in key order.
    fn measurements(&self) -> Vec<Measurement> {
        self.map
            .iter()
            .map(
                |((workload, size, arm, quantity), (guarantee, unit, samples))| Measurement {
                    workload: workload.clone(),
                    arm: arm.clone(),
                    guarantee: *guarantee,
                    size: *size,
                    quantity: quantity.clone(),
                    unit: unit.clone(),
                    samples: samples.clone(),
                },
            )
            .collect()
    }

    /// A fragment merged in: each measurement's samples after the ones
    /// this already holds for its key, through the same push a live
    /// sample takes, so a replayed quantity is held to the gate's list as
    /// a live one is.
    fn extend(&mut self, m: &[Measurement]) {
        for x in m {
            for &v in &x.samples {
                self.push(
                    &x.workload,
                    x.size,
                    &x.arm,
                    x.guarantee,
                    (&x.quantity, &x.unit),
                    v,
                );
            }
        }
    }

    fn push(
        &mut self,
        workload: &str,
        size: Option<u64>,
        arm: &str,
        guarantee: Guarantee,
        (quantity, unit): (&str, &str),
        v: f64,
    ) {
        // A quantity the gate has no direction for is a quantity the gate
        // refuses to judge, and it refuses at gate time -- after the run
        // that produced it. This is the one place a quantity enters a row,
        // so it is the place to find out, and there is no second list to
        // drift from: `higher_is_better` is the list.
        assert!(
            gate::higher_is_better(quantity).is_some(),
            "quantity {quantity:?} has no direction; add it to gate::higher_is_better"
        );
        // A phase that did not run has no sample. Its rate is the NaN the
        // pass left where the rate would be: the plan's passes left the
        // phase out (`bench run --passes`), or the arm cannot run it (one
        // with no ordered scan has no scan pass). JSON has no NaN, serde
        // writes one as null, and a null among a row's samples is a row
        // that `Row::read` refuses whole -- the first quick row with
        // `faster` in it was written and then read by neither the gate nor
        // the figures.
        if v.is_nan() {
            return;
        }
        // The liar build's red input reaches a row as it reaches `ab`.
        let v = lied(arm, quantity, v);
        self.map
            .entry((
                workload.to_string(),
                size,
                arm.to_string(),
                quantity.to_string(),
            ))
            .or_insert_with(|| (guarantee, unit.to_string(), Vec::new()))
            .2
            .push(v);
    }
}

/// The directory a run builds its stores under, made fresh: every stale
/// working directory goes first, not just this process's. The store a
/// run builds is removed when `run` returns, so a run that is KILLED
/// leaves it -- and at full scale that is tens of gigabytes. Two
/// cancelled runs on the self-hosted M2 stranded their stores and
/// nothing reclaimed them, because the cleanup here only knew its own
/// pid. A directory whose process lives is its own, and is left. Apart from
/// `run` so that a bounded run can write the scan floor's file here
/// before it enters its bound (`write_scan_floor`).
pub fn prepare_root() -> Result<PathBuf, String> {
    let tmp = std::env::temp_dir();
    clear_over(&tmp);
    let root = tmp.join(format!("supdb-bench-{}", std::process::id()));
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    Ok(root)
}

/// Removes the working directories of runs that are over from `tmp`.
fn clear_over(tmp: &Path) {
    if let Ok(entries) = std::fs::read_dir(tmp) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let of = name.to_str().and_then(|n| n.strip_prefix("supdb-bench-"));
            // The name ends in the pid, or goes on past it for a file beside.
            let pid = of.map(|n| n.split('-').next().unwrap_or(n).parse::<u32>());
            let lives = |pid: u32| {
                pid != std::process::id()
                    && std::num::NonZeroU32::new(pid).is_some_and(crate::bound::alive)
            };
            if of.is_some() && !pid.is_some_and(|p| p.is_ok_and(lives)) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// The scan floor's file size for a ladder topping at `top`: the top
/// rung's records of `record` bytes each, key and value, capped
/// (`SCAN_FLOOR_CAP`).
pub fn scan_floor_bytes(top: u64, record: usize) -> u64 {
    let rung = crate::ladder(top).last().copied().unwrap_or(0);
    (rung * record as u64).min(SCAN_FLOOR_CAP)
}

/// The binary's stamp of the engine it was built from, `-dirty` and all
/// (`build.rs`), which every row carries and a resume is held to.
pub fn sha() -> &'static str {
    option_env!("SUPDB_SHA").unwrap_or("unknown")
}

/// The engine's features this binary links (`build.rs`): `cipher`, or
/// `none` for the library as it ships. The row's `build` begins with them.
pub fn features() -> &'static str {
    option_env!("SUPDB_FEATURES").unwrap_or("unknown")
}

/// The compiler that built this binary, the row's `rustc`.
pub fn rustc() -> &'static str {
    option_env!("SUPDB_RUSTC").unwrap_or("unknown")
}

/// The flags every engine of this binary was compiled with, the row's
/// `build` (`build.rs`, `.cargo/config.toml`), which a resume is held to.
pub fn build() -> &'static str {
    option_env!("SUPDB_BUILD").unwrap_or("unknown")
}

/// What a run of `arms` is built from, the row's `build` and its ledger's:
/// the binary's own (`build`), and for a run with an arm of the first
/// version the stamp of the library it opens for them, which is built
/// apart and by another compiler (`v0::stamp`).
pub fn build_of(arms: &[String]) -> Result<String, String> {
    if !arms
        .iter()
        .any(|a| crate::cells::FIRST.contains(&a.as_str()))
    {
        return Ok(build().to_string());
    }
    let first = crate::v0::stamp()?;
    Ok(format!("{}; the first version: {first}", build()))
}

/// A run taken up from its ledger (`bench run --resume DIR`): the ledger
/// and its head, and whether a cut rep keeps the passes it holds
/// (`--resume-passes`) rather than being taken again whole.
pub struct Resume {
    pub ledger: Ledger,
    pub head: Head,
    pub passes_only: bool,
}

/// The order a rep runs its arms in, as indices into the plan's arms: a
/// different one each rep, so that no arm keeps one predecessor.
///
/// What a pass leaves is a variable of the pass after it, and in the
/// plan's order every rep an arm's pass followed the same arm's: `supdb`,
/// first in the roster, followed the last, which since FASTER joined is
/// FASTER's, and a load of ten thousand keys straight after FASTER's pass
/// reads a seventh slower than the same load after any other arm's --
/// the same code, 9.8 ms against 8.1 to 8.7 with four arms of one load
/// path set after LMDB's, FASTER's, RocksDB's and each other's passes in
/// one run, whichever of the four stood where. So a row compared `supdb` after
/// FASTER with `rocksdb-tuned` after LMDB, in every rep of every rung.
///
/// Rep `r` starts at arm `r - 1` and steps by the `r - 1`th of the strides
/// that share no factor with the arm count, each a permutation: with
/// distinct strides an arm's predecessor within the rep is a different arm
/// in each, for as many reps as there are such strides (eight for fifteen
/// arms), and two arms alternate. The warmup and the first rep run in the
/// plan's order. A function of the count and the rep alone, so a run
/// taken up from its ledger orders a rep as the run that was cut did.
pub fn rep_order(arms: usize, rep: usize) -> Vec<usize> {
    if arms < 2 || rep == 0 {
        return (0..arms).collect();
    }
    fn gcd(a: usize, b: usize) -> usize {
        if b == 0 {
            a
        } else {
            gcd(b, a % b)
        }
    }
    let k = rep - 1;
    let strides: Vec<usize> = (1..arms).filter(|s| gcd(*s, arms) == 1).collect();
    let stride = strides[k % strides.len()];
    (0..arms).map(|i| (k + i * stride) % arms).collect()
}

/// The seam a test cuts a run at: `SUPDB_BENCH_STOP_AFTER=<size>-<rep>`
/// ends the run, its ledger left as it stands, once that rep's file is
/// written, and `<size>-<rep>-<arm>` once that arm's pass is: the state
/// an interrupt leaves, chosen rather than waited for.
pub const STOP_AFTER: &str = "SUPDB_BENCH_STOP_AFTER";

/// The seam's (rung, rep, arm), or none for a value that is not one.
fn stop_after(v: &str) -> Option<(u64, usize, Option<String>)> {
    let mut it = v.splitn(3, '-');
    let size = it.next()?.trim().parse().ok()?;
    let rep = it.next()?.trim().parse().ok()?;
    Some((size, rep, it.next().map(str::to_string)))
}

/// The first rep a ladder runs: the warmup, rep zero, where the arms
/// share this process, and none where each pass has a process of its
/// own (`Plan::fresh_process`). A warmup warms a process, and a pass in
/// a fresh one has nothing warmed and its store removed after it, while
/// under a bound every rep costs what the first does: the warmup was a
/// quarter of every bounded row for a result no row held.
pub fn first_rep(plan: &Plan) -> usize {
    usize::from(plan.fresh_process)
}

/// The seek floors, under a bound: the device's random read over the
/// scan floor's file, cold, and again over the same offsets; nothing
/// unbounded. Pushed into `s` after the warmup, and the line's text
/// either way.
fn seek_floors(floor: &Path, bounded: bool, s: &mut Samples, rep: usize) -> Result<String, String> {
    if !bounded {
        return Ok(String::new());
    }
    drop_cache(floor)?;
    let first = seek_floor(floor)?;
    drop_cache(floor)?;
    let again = seek_floor(floor)?;
    if rep > 0 {
        for (name, f) in [("seek-floor", &first), ("seek-floor-again", &again)] {
            s.push(
                name,
                None,
                FLOOR_ARM,
                Guarantee::Buffered,
                ("p50_us", "us"),
                f.p50_us,
            );
            s.push(
                name,
                None,
                FLOOR_ARM,
                Guarantee::Buffered,
                ("p99_us", "us"),
                f.p99_us,
            );
        }
    }
    Ok(format!(
        "  seek p50 {:>7.0} p99 {:>7.0} us x{:.2}  again p50 {:>7.0} p99 {:>7.0} us x{:.2}",
        first.p50_us,
        first.p99_us,
        first.amplification,
        again.p50_us,
        again.p99_us,
        again.amplification
    ))
}

/// The floors at a sitting's start: what the device does with no engine
/// in the way, once a rep after a warmup, as one fragment. The page
/// floor's mappings go to `fresh`, held to the run's end.
#[allow(clippy::too_many_arguments)]
fn start_floors(
    root: &Path,
    plan: &Plan,
    payload: &Payload,
    floor: &Path,
    floor_bytes: u64,
    fresh: &mut Vec<FreshPages>,
    log: &mut dyn FnMut(&str),
    started: Instant,
) -> Result<Vec<Measurement>, String> {
    let bounded = plan.bound.is_some();
    let mut s = Samples::new();
    for rep in 0..=plan.reps {
        let wal = wal_floor(root, plan, payload)?;
        let scan = scan_floor(root, floor_bytes)?;
        let seek = seek_floors(floor, bounded, &mut s, rep)?;
        let mem = chase_floor();
        let (page, held) = page_floor()?;
        hold_floor(plan, fresh, held);
        if rep > 0 {
            s.push(
                "wal-floor",
                None,
                FLOOR_ARM,
                Guarantee::Durable,
                ("ops_per_s", "ops/s"),
                wal,
            );
            // No guarantee applies to a read of a file; the field is
            // required, and buffered is the one that claims nothing.
            s.push(
                "scan-floor",
                None,
                FLOOR_ARM,
                Guarantee::Buffered,
                ("bytes_per_s", "B/s"),
                scan,
            );
            s.push(
                "chase-floor",
                None,
                FLOOR_ARM,
                Guarantee::Buffered,
                ("ops_per_s", "chases/s"),
                mem,
            );
            s.push(
                "page-floor",
                None,
                FLOOR_ARM,
                Guarantee::Buffered,
                ("pages_per_s", "pages/s"),
                page,
            );
        }
        log(&format!(
            "{:>7}s  floors rep {rep}{}  wal {wal:>10.0} ops/s  mmap {:>8.2} GB/s  chase {:>9.0}/s  page {:>5.2} us{seek}",
            started.elapsed().as_secs(),
            if rep == 0 { " (warmup)" } else { "" },
            scan / 1e9,
            mem,
            1e6 / page,
        ));
    }
    Ok(s.measurements())
}

/// A pass's quantities as the row holds them, for the arm's rep: the one
/// place a pass enters a row, whether it just ran or is replayed from
/// the ledger.
fn pass_measurements(size: u64, arm: &str, g: Guarantee, one: &OnePass) -> Vec<Measurement> {
    let mut s = Samples::new();
    let sz = Some(size);
    if let Some(b) = one.bound_start_bytes {
        s.push(AUDIT_WORKLOAD, sz, arm, g, ("group_bytes", "B"), b as f64);
    }
    if let Some(b) = one.start_process_bytes {
        s.push(AUDIT_WORKLOAD, sz, arm, g, ("process_bytes", "B"), b as f64);
    }
    if let Some(b) = one.bound_room_above {
        s.push(
            AUDIT_WORKLOAD,
            sz,
            arm,
            g,
            ("room_above_bytes", "B"),
            b as f64,
        );
    }
    if let Some(n) = one.malloc_heaps {
        s.push(AUDIT_WORKLOAD, sz, arm, g, (MALLOC_HEAPS, "1"), n as f64);
    }
    if let Some(a) = one.appended_per_record {
        s.push(AUDIT_WORKLOAD, sz, arm, g, ("appended_per_record", "1"), a);
    }
    if let Some(c) = one.block_cache {
        s.push(
            AUDIT_WORKLOAD,
            sz,
            arm,
            g,
            ("block_cache_bytes", "B"),
            c as f64,
        );
    }
    if let Some(r) = one.store_to_bound {
        s.push(AUDIT_WORKLOAD, sz, arm, g, ("store_to_bound", "B/B"), r);
    }
    for (prefix, bg) in [
        ("load", &one.load_background),
        ("shuffled", &one.shuffled_background),
        ("read", &one.read_background),
    ] {
        for (name, x) in bg {
            let q = format!("{prefix}_{name}");
            s.push(AUDIT_WORKLOAD, sz, arm, g, (q.as_str(), "1"), *x as f64);
        }
    }
    for (q, unit, x) in [
        ("load_stall_us", "µs", one.load_stall_us),
        ("shuffled_stall_us", "µs", one.shuffled_stall_us),
        ("write_buffer_bytes", "B", one.write_buffer),
        ("memtable_entries", "entries", one.memtable_entries),
    ] {
        if let Some(x) = x {
            s.push(AUDIT_WORKLOAD, sz, arm, g, (q, unit), x as f64);
        }
    }
    if let Some(d) = one.ops_div {
        s.push(AUDIT_WORKLOAD, sz, arm, g, ("ops_div", "1"), d as f64);
    }
    s.push(
        "load",
        sz,
        arm,
        g,
        ("commit_p99_us", "µs"),
        one.load_commit_p99_us,
    );
    s.push(
        "load-shuffled",
        sz,
        arm,
        g,
        ("commit_p99_us", "µs"),
        one.shuffled_commit_p99_us,
    );
    // The commits each load's tail was taken over.
    for (w, n) in [
        ("load", one.load_commits),
        ("load-shuffled", one.shuffled_commits),
    ] {
        if let Some(n) = n {
            s.push(w, sz, arm, g, ("commits", "commits"), n as f64);
        }
    }
    let own = one.beside.iter().map(|b| (BESIDE_WORKLOAD, b));
    let paced = one.beside_paced.iter().map(|p| (p.workload(), &p.got));
    for (w, b) in own.chain(paced) {
        if let Some(n) = b.rewrites {
            s.push(w, sz, arm, g, ("rewrites", "rewrites"), n as f64);
        }
    }
    let paced = one.beside_paced.iter().map(|p| (p.workload(), p.cells()));
    let own = one.beside.iter().map(|b| (BESIDE_WORKLOAD, b.quantities()));
    for (w, cells) in own.chain(paced) {
        for (q, x) in cells {
            let unit = if q.ends_with("_us") {
                "µs"
            } else if is_tail_count(q) {
                q
            } else if q == "device_bytes_per_byte" {
                "B/B"
            } else {
                "ops/s"
            };
            s.push(w, sz, arm, g, (q, unit), x);
        }
    }
    if let Some(p) = &one.load_put {
        let w = LOAD_PUT_WORKLOAD;
        s.push(w, sz, arm, g, ("ops_per_s", "ops/s"), p.ops_s);
        s.push(w, sz, arm, g, ("commit_p99_us", "µs"), p.commit_p99_us);
        s.push(w, sz, arm, g, ("commits", "commits"), p.commits as f64);
    }
    for (threads, v) in &one.absent_s {
        let q = threaded_quantity("reads_per_s", *threads);
        let quantity = (q.as_str(), "reads/s");
        s.push(absent::WORKLOAD, sz, arm, g, quantity, *v);
    }
    for (q, x) in one.memory.iter().flat_map(Memory::quantities) {
        s.push(memory::WORKLOAD, sz, arm, g, (q.as_str(), "B"), x);
    }
    for (w, m) in [
        (MULTI_WORKLOAD, &one.multi),
        (HELDOUT_WORKLOAD, &one.heldout),
    ] {
        if let Some(m) = m {
            s.push(w, sz, arm, g, ("ops_per_s", "values/s"), m.appends_s);
            let q = threaded_quantity("reads_per_s", 1);
            s.push(w, sz, arm, g, (q.as_str(), "keys/s"), m.reads_s);
            s.push(
                &latency_phase(w),
                sz,
                arm,
                g,
                ("p99_us", "µs"),
                m.read_p99_us,
            );
        }
    }
    if let Some((l, b)) = one.sst_levels {
        s.push(
            AUDIT_WORKLOAD,
            sz,
            arm,
            g,
            ("sst_levels", "levels"),
            l as f64,
        );
        s.push(
            AUDIT_WORKLOAD,
            sz,
            arm,
            g,
            ("sst_files_below_l0", "files"),
            b as f64,
        );
    }
    s.push("load", sz, arm, g, ("ops_per_s", "ops/s"), one.load_ops_s);
    s.push(
        "load",
        sz,
        arm,
        g,
        ("device_bytes_per_byte", "B/B"),
        one.load_bpb,
    );
    s.push(
        "load",
        sz,
        arm,
        g,
        ("handed_bytes_per_byte", "B/B"),
        one.load_handed_bpb,
    );
    s.push(
        "load",
        sz,
        arm,
        g,
        ("fs_bytes_per_byte", "B/B"),
        one.load_fs_bpb,
    );
    s.push(
        "load",
        sz,
        arm,
        g,
        ("bytes_on_disk_per_byte", "B/B"),
        one.disk_bpb,
    );
    s.push(
        "load-shuffled",
        sz,
        arm,
        g,
        ("ops_per_s", "ops/s"),
        one.shuffled_ops_s,
    );
    s.push(
        "load-shuffled",
        sz,
        arm,
        g,
        ("device_bytes_per_byte", "B/B"),
        one.shuffled_bpb,
    );
    let one_thread = threaded_quantity("reads_per_s", 1);
    s.push(
        "read",
        sz,
        arm,
        g,
        (one_thread.as_str(), "reads/s"),
        one.reads_s,
    );
    s.push(READ_LATENCY, sz, arm, g, ("p99_us", "µs"), one.p99_us);
    s.push(
        "scan",
        sz,
        arm,
        g,
        ("entries_per_s", "entries/s"),
        one.scan_entries_s,
    );
    s.push(
        COLD_WORKLOAD,
        sz,
        arm,
        g,
        ("reads_per_s", "reads/s"),
        one.read_cold_s,
    );
    for (pct, v) in &one.scan_lag {
        let q = format!("entries_per_s{}", lag_suffix(*pct));
        s.push("scan-lag", sz, arm, g, (q.as_str(), "entries/s"), *v);
    }
    for (pct, v) in &one.burst_lag {
        let q = format!("updates_per_s{}", lag_suffix(*pct));
        s.push("scan-lag", sz, arm, g, (q.as_str(), "ops/s"), *v);
    }
    for (threads, v) in &one.reads_s_threaded {
        let q = threaded_quantity("reads_per_s", *threads);
        s.push("read", sz, arm, g, (q.as_str(), "reads/s"), *v);
    }
    for (threads, v) in &one.scan_entries_s_threaded {
        let q = threaded_quantity("entries_per_s", *threads);
        s.push("scan", sz, arm, g, (q.as_str(), "entries/s"), *v);
    }
    for (letter, ops_s) in &one.mix100_ops_s {
        s.push(
            &format!("mix100-{letter}"),
            sz,
            arm,
            g,
            ("ops_per_s", "ops/s"),
            *ops_s,
        );
    }
    for (letter, ops_s) in &one.mix100s_ops_s {
        s.push(
            &format!("mix100s-{letter}"),
            sz,
            arm,
            g,
            ("ops_per_s", "ops/s"),
            *ops_s,
        );
    }
    for (letter, ops_s) in &one.ycsb1_ops_s {
        s.push(
            &format!("{}-{letter}", ycsb::FAMILY),
            sz,
            arm,
            g,
            ("ops_per_s", "ops/s"),
            *ops_s,
        );
    }
    for (threads, v) in &one.scan_mixed_threaded {
        let q = threaded_quantity("entries_per_s", *threads);
        s.push("scan-mixed", sz, arm, g, (q.as_str(), "entries/s"), *v);
    }
    for (name, threads, v) in &one.mix_threaded {
        let q = threaded_quantity("ops_per_s", *threads);
        let w = format!("threads-{name}");
        s.push(&w, sz, arm, g, (q.as_str(), "ops/s"), *v);
    }
    if let Some(h) = one.snapshot_held {
        for (q, x) in h.quantities() {
            s.push(SNAPSHOT_HOLD, sz, arm, g, (q, "B/B"), x);
        }
    }
    for (workload, r) in one.recoveries() {
        s.push(workload, sz, arm, g, ("open_ms", "ms"), r.open_ms);
        if let Some(us) = r.first_read_us {
            s.push(workload, sz, arm, g, ("first_read_us", "µs"), us);
        }
        if let Some(n) = r.unrecovered_batches {
            let q = ("unrecovered_batches", "batches");
            s.push(workload, sz, arm, g, q, n as f64);
        }
        for (q, c) in r.colds() {
            let (ms, by, first) = cold_quantities(q);
            s.push(workload, sz, arm, g, (ms, "ms"), c.ms);
            s.push(workload, sz, arm, g, (by, "B"), c.read_bytes as f64);
            if let Some(us) = c.first_read_us {
                s.push(workload, sz, arm, g, (first, "µs"), us);
            }
        }
        for (q, v) in r.replayed_quantities() {
            s.push(workload, sz, arm, g, (q, "B"), v as f64);
        }
    }
    // Each phase's operations, and its seconds.
    for (workload, suffix, n) in &one.phase_ops {
        let q = format!("ops{suffix}");
        s.push(workload, sz, arm, g, (q.as_str(), "ops"), *n as f64);
    }
    for (workload, suffix, x) in &one.phase_secs {
        let q = format!("secs{suffix}");
        s.push(workload, sz, arm, g, (q.as_str(), "s"), *x);
    }
    for (workload, suffix, x) in &one.phase_cpu {
        let q = format!("{CPU_PER_OP}{suffix}");
        s.push(workload, sz, arm, g, (q.as_str(), "µs/op"), *x);
    }
    // The counts around each phase, a bounded row's only.
    for (workload, suffix, c) in one.counts_kept() {
        for (base, v) in c.each() {
            let Some(v) = v else { continue };
            let q = format!("{base}{suffix}");
            s.push(workload, sz, arm, g, (q.as_str(), count_unit(base)), v);
        }
    }
    s.measurements()
}

/// An arm's rep as the ledger holds it: its pass's measurements into
/// `s`, or its kill into `killed`.
#[allow(clippy::too_many_arguments)]
fn replay_arm(
    l: &Ledger,
    size: u64,
    rep: usize,
    arm: &str,
    s: &mut Samples,
    killed: &mut Vec<Kill>,
    cold_refused: &mut Vec<ColdRefused>,
    cuts: &mut Vec<Cut>,
    left: &mut Vec<(String, String)>,
) -> Result<(), String> {
    if let Some(frag) = l
        .read_pass(size, rep, arm)
        .map_err(|e| format!("the run's ledger, {arm} at rep {rep} of {size}: {e}"))?
    {
        s.extend(&frag);
        cuts.extend(
            l.read_cut(size, rep, arm)
                .map_err(|e| format!("the run's ledger, {arm} at rep {rep} of {size}: {e}"))?,
        );
        left.extend(
            l.read_left(size, rep, arm)
                .map_err(|e| format!("the run's ledger, {arm} at rep {rep} of {size}: {e}"))?,
        );
        if let Some(r) = l
            .read_refused(size, rep, arm)
            .map_err(|e| format!("the run's ledger, {arm} at rep {rep} of {size}: {e}"))?
        {
            cold_refused.push(r);
        }
        // Beside a pass that stands, its memory pass's (`with_memory`).
        killed.extend(
            l.read_memory_kill(size, rep, arm)
                .map_err(|e| format!("the run's ledger, {arm} at rep {rep} of {size}: {e}"))?,
        );
        return Ok(());
    }
    if let Some(k) = l
        .read_kill(size, rep, arm)
        .map_err(|e| format!("the run's ledger, {arm} at rep {rep} of {size}: {e}"))?
    {
        killed.push(k);
        return Ok(());
    }
    Err(format!(
        "the run's ledger holds neither a pass nor a kill of {arm} at rep {rep} of {size}, \
         in a rep it calls whole"
    ))
}

pub fn run(
    plan: &Plan,
    machine: MachineInfo,
    log: &mut dyn FnMut(&str),
    bank: Option<&Path>,
    root: &Path,
    resume: Option<Resume>,
) -> Result<Row, String> {
    engines::check_matched(&plan.arms, root)?;
    // The run's identity: its own, with a fresh ledger under the runs
    // directory where there is one, or the ledger's for a run taken up,
    // whose row is the row its first sitting began.
    let resumed = resume.is_some();
    let (utc, first_machine, sha, rustc, mut resumptions, ledger, passes_only) = match resume {
        Some(r) => (
            r.head.utc,
            r.head.machine,
            r.head.sha,
            r.head.rustc,
            r.head.resumptions,
            Some(r.ledger),
            r.passes_only,
        ),
        None => {
            let utc = crate::row::utc_now();
            let ledger = match bank {
                Some(out) => {
                    let head = Head {
                        utc: utc.clone(),
                        sha: sha().to_string(),
                        rustc: rustc().to_string(),
                        build: build_of(&plan.arms)?,
                        machine: machine.clone(),
                        plan: plan.clone(),
                        resumptions: Vec::new(),
                    };
                    Some(Ledger::create(out, &head).map_err(|e| format!("the run's ledger: {e}"))?)
                }
                None => None,
            };
            (
                utc,
                machine.clone(),
                sha().to_string(),
                rustc().to_string(),
                Vec::new(),
                ledger,
                false,
            )
        }
    };
    let ledger_err = |what: &str, e: std::io::Error| format!("the run's ledger, {what}: {e}");

    let rungs = ladder_from(plan.bottom, plan.top);
    let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
    let mut s = Samples::new();
    let mut killed: Vec<Kill> = Vec::new();
    let mut cold_refused: Vec<ColdRefused> = Vec::new();
    let mut cuts: Vec<Cut> = Vec::new();
    let mut left: Vec<(String, String)> = Vec::new();
    let started = Instant::now();
    let first = first_rep(plan);
    let stop = std::env::var(STOP_AFTER).ok().and_then(|v| stop_after(&v));

    // What the ledger holds: every earlier sitting's floors, and which
    // reps are whole. A cut rep is taken again whole, from its first
    // arm, its kills kept for the row, unless the resume keeps passes.
    let mut sittings = 0;
    if let Some(l) = &ledger {
        for f in l.read_floors().map_err(|e| ledger_err("its floors", e))? {
            s.extend(&f);
            sittings += 1;
        }
    }
    let mut todo: Vec<(u64, usize, Vec<String>)> = Vec::new();
    let mut passes_kept = false;
    for &size in &rungs {
        for rep in first..=plan.reps {
            let Some(l) = &ledger else {
                todo.push((size, rep, plan.arms.clone()));
                continue;
            };
            match l.rep_state(size, rep, &plan.arms) {
                RepState::Whole => {}
                RepState::Cut(done) if passes_only => {
                    passes_kept |= !done.is_empty();
                    let left: Vec<String> = plan
                        .arms
                        .iter()
                        .filter(|a| !done.contains(a))
                        .cloned()
                        .collect();
                    todo.push((size, rep, left));
                }
                RepState::Cut(done) => {
                    if !done.is_empty() {
                        log(&format!(
                            "rep {rep} at {size} was cut after {}; taken again whole",
                            done.join(",")
                        ));
                        l.forget_rep(size, rep, &plan.arms)
                            .map_err(|e| ledger_err("a cut rep", e))?;
                    }
                    todo.push((size, rep, plan.arms.clone()));
                }
            }
        }
    }

    // The floors first, for a sitting that runs anything: what the
    // device does with no engine in the way, taken again at every
    // sitting since the host may have moved between them.
    let floor_bytes = scan_floor_bytes(
        *rungs.last().unwrap_or(&0),
        plan.keys.key_len() + plan.value_size,
    );
    let floor = root.join("scan-floor.dat");
    // The page floor's mappings, held to the row's end (`FreshPages`).
    let mut fresh: Vec<FreshPages> = Vec::new();
    let bounded = plan.bound.is_some();
    if let Some((size, rep, _)) = todo.first() {
        if resumed {
            resumptions.push(Resumption {
                utc: crate::row::utc_now(),
                size: *size,
                rep: *rep,
                passes_kept,
                machine: Some(machine.clone()),
            });
            if let Some(l) = &ledger {
                l.write_head(&Head {
                    utc: utc.clone(),
                    sha: sha.clone(),
                    rustc: rustc.clone(),
                    build: build_of(&plan.arms)?,
                    machine: first_machine.clone(),
                    plan: plan.clone(),
                    resumptions: resumptions.clone(),
                })
                .map_err(|e| ledger_err("its head", e))?;
            }
            log(&format!(
                "{:>7}s  taken up at rep {rep} of {size}, sitting {}",
                started.elapsed().as_secs(),
                sittings + 1
            ));
        }
        // A duet's two sides are on one host at one moment, which no floor
        // tells apart, so it reads none.
        let floors = if crate::duet::on() {
            Vec::new()
        } else {
            start_floors(
                root,
                plan,
                &payload,
                &floor,
                floor_bytes,
                &mut fresh,
                log,
                started,
            )?
        };
        if let Some(l) = &ledger {
            l.write_floors(sittings, &floors)
                .map_err(|e| ledger_err("its floors", e))?;
        }
        s.extend(&floors);
    }
    // The scan floor's file is dead weight from here: it is the top rung's
    // bytes capped at four gibibytes, and at `full` it sat on all four for
    // the whole rung phase -- the days-long part, on the host that ran out
    // of disk. Reclaimed here rather than by the cleanup at the end, which
    // a killed run never reaches. The WAL floor already removes its own.
    // Under a bound the file stays: the seek floors read it after every
    // rep of every rung, as the page floor is sampled, and a bounded
    // ladder's top is a gigabyte or so of it.
    if bounded {
        log(&format!(
            "{:>7}s  the scan floor's file stays for the seek floors, {:.1} GB",
            started.elapsed().as_secs(),
            floor_bytes as f64 / 1e9
        ));
    } else if let Ok(m) = std::fs::metadata(&floor) {
        let bytes = m.len();
        if std::fs::remove_file(&floor).is_ok() {
            log(&format!(
                "{:>7}s  reclaimed the scan floor's file, {:.1} GB",
                started.elapsed().as_secs(),
                bytes as f64 / 1e9
            ));
        }
    }

    let unbounded = memory::CacheGroup::default();
    let mut banked = true;
    for &size in &rungs {
        // Refuse a rung that cannot fit before starting it, rather than
        // dying part way through: a rung that dies on a full disk costs
        // every hour it had already spent. If it refuses a rung you believe
        // fits, the message names both numbers. A rung the ledger holds
        // whole runs nothing and is not refused.
        let need = disk_need(plan, size);
        if todo.iter().any(|(sz, _, _)| *sz == size) {
            if let Some(free) = free_bytes(root) {
                if free < need {
                    return Err(format!(
                        "rung {size} needs about {:.0} GB and {:.0} GB is free where the \
                         stores are built ({}); the rungs below it are already written",
                        need as f64 / 1e9,
                        free as f64 / 1e9,
                        root.display()
                    ));
                }
            }
        }
        let map_gb = lmdb_map_gb(size, plan.keys.key_len() + plan.value_size);
        // A rung taken up in one process past its warmup warms this process
        // too: a round whose passes nothing records.
        let up = todo.iter().find(|t| t.0 == size);
        if let Some((_, rep, _)) = up.filter(|t| resumed && first == 0 && t.1 > 0) {
            for arm in &plan.arms {
                let dir = root.join(format!("{arm}-{size}-again"));
                let one = one_pass(arm, &dir, size, map_gb, plan, &payload, None)?;
                let _ = std::fs::remove_dir_all(&dir);
                log(&format!(
                    "{:>7}s  size {size:>9}  a round unrecorded before rep {rep} (warmup)  \
                     {arm:<15} load {:>10.0} ops/s",
                    started.elapsed().as_secs(),
                    one.load_ops_s
                ));
            }
        }
        for rep in first..=plan.reps {
            // The kills of the rep's earlier takes, cut and taken again
            // (`Ledger::forget_rep`): the row's whatever this take does.
            if let Some(l) = &ledger {
                killed.extend(
                    l.read_kept_kills(size, rep)
                        .map_err(|e| ledger_err("a cut rep's kills", e))?,
                );
            }
            let Some((_, _, arms_to_run)) = todo.iter().find(|(sz, r, _)| *sz == size && *r == rep)
            else {
                // A rep the ledger holds whole: replayed, each arm's pass
                // or kill and then the floors sampled after it.
                let l = ledger.as_ref().expect("a rep is whole only in a ledger");
                for arm in &plan.arms {
                    replay_arm(
                        l,
                        size,
                        rep,
                        arm,
                        &mut s,
                        &mut killed,
                        &mut cold_refused,
                        &mut cuts,
                        &mut left,
                    )?;
                }
                let frag = l
                    .read_rep(size, rep)
                    .map_err(|e| ledger_err("a rep", e))?
                    .unwrap_or_default();
                s.extend(&frag);
                continue;
            };
            for ai in rep_order(plan.arms.len(), rep) {
                let arm = &plan.arms[ai];
                if !arms_to_run.contains(arm) {
                    let l = ledger.as_ref().expect("a pass is kept only in a ledger");
                    replay_arm(
                        l,
                        size,
                        rep,
                        arm,
                        &mut s,
                        &mut killed,
                        &mut cold_refused,
                        &mut cuts,
                        &mut left,
                    )?;
                    continue;
                }
                let g = engines::guarantee(arm).expect("checked at start");
                let dir = root.join(format!("{arm}-{size}-{rep}"));
                let outcome = if plan.fresh_process {
                    pass_in_child(arm, &dir, size, rep, map_gb, plan)?
                } else {
                    crate::duet::place_sink(arm, rep);
                    PassOutcome::Done(Box::new(one_pass(
                        arm, &dir, size, map_gb, plan, &payload, None,
                    )?))
                };
                let _ = std::fs::remove_dir_all(&dir);
                let outcome = with_memory(outcome, arm, &dir, size, rep, plan, &unbounded)?;
                match outcome {
                    PassOutcome::Killed(k) => {
                        log(&format!(
                            "{:>7}s  size {size:>9}  rep {rep}  {arm:<15} KILLED under the bound{}{}",
                            started.elapsed().as_secs(),
                            k.after(),
                            match (k.rss_bytes, k.cache_bytes) {
                                (Some(r), Some(c)) => format!(
                                    ", the group at {} MB anon, {} MB cache and {} MB shared there",
                                    r >> 20,
                                    c >> 20,
                                    k.shared_bytes.unwrap_or(0) >> 20
                                ),
                                _ => String::new(),
                            },
                        ));
                        if let Some(l) = &ledger {
                            l.write_kill(&k).map_err(|e| ledger_err("a kill", e))?;
                        }
                        killed.push(k);
                    }
                    PassOutcome::Done(one) => {
                        if let Some(k) = &one.memory_kill {
                            log(&format!(
                                "{:>7}s  size {size:>9}  rep {rep}  {arm:<15} its memory pass KILLED under the bound{}; its own pass stands",
                                started.elapsed().as_secs(),
                                k.after(),
                            ));
                            if let Some(l) = &ledger {
                                l.write_kill(k).map_err(|e| ledger_err("a kill", e))?;
                            }
                            killed.push(k.clone());
                        }
                        if let Some(note) = audit_note(arm, size, rep, &one) {
                            log(&note);
                        }
                        let limit = plan.bound.as_ref().map(|b| b.limit());
                        if let Some(note) = room_note(arm, size, rep, one.bound_room_above, limit) {
                            log(&note);
                        }
                        let frag = if rep > 0 {
                            pass_measurements(size, arm, g, &one)
                        } else {
                            Vec::new()
                        };
                        // The warmup's refusal goes with its cells.
                        let refused = one
                            .cold_refused
                            .as_ref()
                            .filter(|_| rep > 0)
                            .map(|r| ColdRefused { rep, ..r.clone() });
                        // The warmup's cuts go with its cells, as its
                        // refusal does; every one is printed as it ends.
                        let cut: Vec<Cut> = if rep > 0 {
                            one.cut
                                .iter()
                                .map(|(phase, ops, count, secs)| Cut {
                                    arm: arm.clone(),
                                    size,
                                    rep,
                                    phase: phase.clone(),
                                    ops: *ops,
                                    count: *count,
                                    secs: *secs,
                                })
                                .collect()
                        } else {
                            Vec::new()
                        };
                        // And what it has no value for, by the same rule.
                        let without =
                            without(&one.snapshot_held, &one.beside_paced, arm, size, rep);
                        if let Some(l) = &ledger {
                            l.write_cut(size, rep, arm, &cut)
                                .map_err(|e| ledger_err("a cut pass", e))?;
                            l.write_left(size, rep, arm, &without)
                                .map_err(|e| ledger_err("a cell with no value", e))?;
                            l.write_refused(size, rep, arm, refused.as_ref())
                                .map_err(|e| ledger_err("a refused cold cell", e))?;
                            l.write_pass(size, rep, arm, &frag)
                                .map_err(|e| ledger_err("a pass", e))?;
                        }
                        if let Some(r) = refused {
                            log(&format!(
                                "{:>7}s  size {size:>9}  rep {rep}  {arm:<15} cold reads REFUSED, \
                                 left out of the row: {}",
                                started.elapsed().as_secs(),
                                r.describe()
                            ));
                            cold_refused.push(r);
                        }
                        cuts.extend(cut);
                        left.extend(without);
                        s.extend(&frag);
                        let top = *plan.threads.last().unwrap_or(&1);
                        let at_top = |v: &[(usize, f64)]| {
                            v.iter()
                                .find(|(t, _)| *t == top)
                                .map(|(_, v)| *v)
                                .unwrap_or(0.0)
                        };
                        // What the process holds as the next pass opens: a figure
                        // that climbs from pass to pass is memory the passes before
                        // left behind, and it comes out of the next store's cache.
                        // With each pass in a process of its own (`fresh_process`)
                        // this is the parent's, and flat.
                        let rss = resident_bytes()
                            .map(|b| format!("{:.2} GB", b as f64 / 1e9))
                            .unwrap_or_else(|| "-".into());
                        // A bounded pass's self-check per phase: the operating
                        // threads' device bytes cover their major faults, which
                        // cover the group's refaults, or the counts are odd and
                        // the line says so before anyone reads the cells.
                        let counts = one.counts_verdicts();
                        log(&format!(
                            "{:>7}s  size {size:>9}  rep {rep}{}  {arm:<15} load {:>10.0} ops/s  read {:>10.0}/s  {top}t {:>10.0}/s  scan {:>11.0}/s  {top}t {:>11.0}/s  mix100-A {:>9.0}/s  prime {:>5.2} us/pg  rss {rss}{counts}",
                            started.elapsed().as_secs(),
                            if rep == 0 { " (warmup)" } else { "" },
                            one.load_ops_s,
                            one.reads_s,
                            at_top(&one.reads_s_threaded),
                            one.scan_entries_s,
                            at_top(&one.scan_entries_s_threaded),
                            one.mix100_ops_s.iter().find(|(l, _)| *l == 'A').map(|(_, v)| *v).unwrap_or(0.0),
                            one.prime_us_per_page,
                        ));
                    }
                }
                if stop.as_ref().is_some_and(|(sz, r, a)| {
                    *sz == size && *r == rep && a.as_deref() == Some(arm.as_str())
                }) {
                    return Err(format!(
                        "{STOP_AFTER}: stopped after the pass of {arm} at rep {rep} of {size}"
                    ));
                }
            }
            // The price of a fresh page as this rep leaves it for the next
            // (`page_floor`): what the pass after it will pay for its
            // tables and its files' pages, read where the loads are and not
            // only at the row's start. Under a bound the seek floors are
            // sampled here too, since the device a rep leaves behind --
            // its queue, the host's cache of what the rep read -- is the
            // device the next pass reads from. The rep's fragment, and the
            // mark that the rep is whole.
            let mut after = Samples::new();
            let floors = match crate::duet::on() {
                true => None,
                false => {
                    let (page, held) = page_floor()?;
                    hold_floor(plan, &mut fresh, held);
                    Some((page, rung_wal_floor(root, plan, size, &payload)?))
                }
            };
            if let Some((page, wal)) = floors.filter(|_| rep > 0) {
                after.push(
                    WAL_FLOOR_RUNG,
                    Some(size),
                    FLOOR_ARM,
                    Guarantee::Durable,
                    ("ops_per_s", "ops/s"),
                    wal,
                );
                after.push(
                    "page-floor",
                    None,
                    FLOOR_ARM,
                    Guarantee::Buffered,
                    ("pages_per_s", "pages/s"),
                    page,
                );
            }
            let seek = seek_floors(&floor, bounded, &mut after, rep)?;
            if !seek.is_empty() {
                log(&format!(
                    "{:>7}s  size {size:>9}  rep {rep}  floors{seek}",
                    started.elapsed().as_secs()
                ));
            }
            let frag = after.measurements();
            if let Some(l) = &ledger {
                l.write_rep(size, rep, &frag)
                    .map_err(|e| ledger_err("a rep", e))?;
            }
            s.extend(&frag);
            if stop
                .as_ref()
                .is_some_and(|(sz, r, a)| *sz == size && *r == rep && a.is_none())
            {
                return Err(format!("{STOP_AFTER}: stopped after rep {rep} of {size}"));
            }
        }
        // Bank the row now that this rung is whole. A rung past the memory
        // line is measured in days and the job carrying it can be killed by
        // a timeout, so the rungs that finished must not depend on the ones
        // that did not.
        if let Some(dir) = bank {
            match row_of(
                &utc,
                &sha,
                &rustc,
                &first_machine,
                plan,
                &s,
                &killed,
                &cold_refused,
                &cuts,
                &left,
                &resumptions,
            )
            .write(dir)
            {
                Ok(p) => {
                    banked = true;
                    log(&format!(
                        "{:>7}s  banked rungs through {size} to {}",
                        started.elapsed().as_secs(),
                        p.display()
                    ))
                }
                Err(e) => {
                    banked = false;
                    log(&format!("could not bank the row: {e}"))
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(root);
    // The ledger is done with once its row is banked; one whose row could
    // not be written stays, as the only record of the run.
    if let Some(l) = ledger {
        if banked {
            if let Err(e) = l.remove() {
                log(&format!("could not remove the run's ledger: {e}"));
            }
        } else {
            log(&format!("the run's ledger stays at {}", l.dir().display()));
        }
    }
    Ok(row_of(
        &utc,
        &sha,
        &rustc,
        &first_machine,
        plan,
        &s,
        &killed,
        &cold_refused,
        &cuts,
        &left,
        &resumptions,
    ))
}

/// What the row is without of a pass, each by its arm and with why
/// (`Row::left_out`): what a held snapshot kept where the pass could not
/// say, and the rates the arm did not hold. None of the warm-up rep, which
/// is no row's.
fn without(
    held: &Option<SnapshotHeld>,
    paced: &[BesidePaced],
    arm: &str,
    size: u64,
    rep: usize,
) -> Vec<(String, String)> {
    if rep == 0 {
        return Vec::new();
    }
    let kept = held.iter().flat_map(SnapshotHeld::left_out);
    kept.map(|(q, why)| (format!("{SNAPSHOT_HOLD} {q}"), why.to_string()))
        .chain(paced.iter().filter_map(BesidePaced::left_out))
        .map(|(cell, why)| {
            (
                arm.to_string(),
                format!("{cell} at {size}, rep {rep}: {why}"),
            )
        })
        .collect()
}

/// The row for the samples taken so far.
///
/// Taken by reference so a run can write it after every rung and again at
/// the end. The file name is derived from the run's utc and sha, so each
/// write replaces the last and the row on disk always holds every rung that
/// has finished. Two `full` runs were lost whole because this was built once,
/// after the last rung: the artifact step never ran, and the only survivor
/// was what the log happened to print.
#[allow(clippy::too_many_arguments)]
fn row_of(
    utc: &str,
    sha: &str,
    rustc: &str,
    machine: &MachineInfo,
    plan: &Plan,
    s: &Samples,
    killed: &[Kill],
    cold_refused: &[ColdRefused],
    cuts: &[Cut],
    left: &[(String, String)],
    resumptions: &[Resumption],
) -> Row {
    // With no limit on the row a memory pass that was killed is the machine's
    // or somebody's, and fails the row as the arm's own pass would.
    let limited = machine.mem_limit_bytes.is_some();
    let (memory_killed, killed) = killed.iter().cloned().partition(|k| k.memory && limited);
    Row {
        utc: utc.to_string(),
        sha: sha.to_string(),
        rustc: rustc.to_string(),
        scale: plan.scale,
        machine: machine.clone(),
        measurements: s.measurements(),
        killed,
        memory_killed,
        cold_refused: cold_refused.to_vec(),
        cut: cuts.to_vec(),
        pass_limit_secs: plan.pass_limit_secs,
        min_pass_secs: Some(plan.min_pass_secs),
        resumptions: resumptions.to_vec(),
        keys: plan.keys,
        value_size: plan.value_size,
        compress: plan.compress,
        // The run stopped at its ledger's head where this is an error.
        build: build_of(&plan.arms).unwrap_or_else(|e| format!("{}; {e}", build())),
        left_out: [left_out(plan), left.to_vec()].concat(),
        opened: engines::opened_with(&plan.arms, plan.bound_bytes()),
        asked: Some(Asked {
            bottom: plan.bottom,
            top: plan.top,
            reps: plan.reps,
        }),
        commits: Commits {
            load: plan.batch as u64,
            mix: MIX_BATCH as u64,
            ycsb: 1,
        },
        fresh_process: Some(plan.fresh_process),
        rocksdb_keeps: engines::ARMS_EVERYWHERE.contains(&"rocksdb-tuned-memtable"),
    }
}

/// The arms a plan's row runs without, in whole or in a workload, each
/// with why: an arm of the roster that cannot take the row's records
/// (`engines::left_out`) or has no room under its bound
/// (`engines::no_room`), and an arm of the plan that cannot take the
/// composite keys of `multi` and the held-out workload, the key and its
/// round (`multi::run`), where the plan runs them. What the row and the
/// run's header carry, by one function.
pub fn left_out(plan: &Plan) -> Vec<(String, String)> {
    let key = plan.keys.key_len();
    let mut out = engines::left_out(key, plan.value_size);
    // And an arm the bound has no room for, where the plan is without it.
    let rungs = ladder_from(plan.bottom, plan.top);
    for arm in engines::ARMS {
        let named = |a: &(String, String)| a.0 == arm;
        if plan.arms.iter().any(|a| a == arm) || out.iter().any(named) {
            continue;
        }
        let why = engines::no_room(arm, &rungs, plan.bound_bytes());
        out.extend(why.map(|why| (arm.to_string(), why)));
    }
    for (on, workload, shape) in [
        (
            plan.passes.multi,
            MULTI_WORKLOAD,
            multi::multi(plan.value_size),
        ),
        (plan.passes.heldout, HELDOUT_WORKLOAD, multi::HELDOUT),
    ] {
        if !on {
            continue;
        }
        let value = shape.mean_size() as usize;
        for arm in &plan.arms {
            if !engines::takes_record(arm, key, plan.value_size) {
                continue;
            }
            if !engines::takes_record(arm, key + 4, value) && !engines::write_once(arm) {
                out.push((
                    arm.clone(),
                    format!(
                        "the {workload} workload: {}",
                        engines::why_not(key + 4, value)
                    ),
                ));
            }
        }
    }
    out
}

/// A rate's NaN across the process boundary a pass crosses as JSON
/// (`pass_in_child`): a phase the plan's passes left out leaves a NaN
/// where its rate would be, JSON has no NaN and serde writes it as null,
/// and a null read back as an `f64` refused the whole result -- every
/// pairing of a subset of the passes under a bound, where each pass has
/// a process of its own. Null is NaN here, both ways.
mod nan_null {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
        if v.is_nan() {
            None::<f64>.serialize(s)
        } else {
            Some(*v).serialize(s)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        Ok(Option::<f64>::deserialize(d)?.unwrap_or(f64::NAN))
    }
}

#[derive(Serialize, Deserialize)]
pub struct OnePass {
    /// The dearer of the pass's two primes, microseconds a page: the
    /// host's price for a load-sized footprint this pass, logged and
    /// paired, never banked.
    #[serde(with = "nan_null")]
    prime_us_per_page: f64,
    /// The read-throughs of its store the pass made before its timed
    /// phases (`rewarm`): what the test of their places counts, never
    /// banked.
    #[serde(default)]
    rewarms: u32,
    #[serde(with = "nan_null")]
    load_ops_s: f64,
    #[serde(with = "nan_null")]
    load_bpb: f64,
    /// What the process handed the kernel across the load's device window
    /// (`LoadBytes::handed`), per byte stored: the engine's write calls.
    /// Absent from a pass taken before it.
    #[serde(with = "nan_null", default = "nan")]
    load_handed_bpb: f64,
    /// The device's bytes less those, per byte stored: the filesystem's own
    /// blocks, net of what the page cache folded. Absent before it.
    #[serde(with = "nan_null", default = "nan")]
    load_fs_bpb: f64,
    /// Bytes the store's files hold on disk after the load, per byte
    /// stored: what a user pays in space, beside what the device was made
    /// to write to get there.
    #[serde(with = "nan_null")]
    disk_bpb: f64,
    #[serde(with = "nan_null")]
    shuffled_ops_s: f64,
    /// The device's bytes a byte stored over the shuffled load, the merges
    /// it owes waited for: an LSM's write amplification, where the ordered
    /// load's keys arrive already merged. NaN in a pass taken before it.
    #[serde(with = "nan_null", default = "nan")]
    shuffled_bpb: f64,
    #[serde(with = "nan_null")]
    reads_s: f64,
    #[serde(with = "nan_null")]
    p99_us: f64,
    #[serde(with = "nan_null")]
    scan_entries_s: f64,
    /// The cold point reads (`cold_reads`), gets a second, NaN where the
    /// pass left them out or ran under a bound. Absent from a pass taken
    /// before them, where it reads as left out.
    #[serde(with = "nan_null", default = "nan")]
    read_cold_s: f64,
    /// The cold cell where the premise refused it (`ColdCell::Refused`),
    /// its rep the run's to set: no rate of it is in `read_cold_s`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cold_refused: Option<crate::row::ColdRefused>,
    /// Scans over a store with this much of itself written and nothing
    /// merged since: (percent updated, entries per second). The axis the
    /// engine's shape lives on -- one fully merged form reads the same
    /// at every point, and a store that defers merging trades this curve
    /// for its write cost.
    scan_lag: Vec<(u64, f64)>,
    /// Each lag point's burst: the updates it wrote over the time it took
    /// to write them, its last batch flushed.
    burst_lag: Vec<(u64, f64)>,
    /// The same reads and scans again over each count in `Plan::threads`:
    /// (threads, aggregate throughput).
    reads_s_threaded: Vec<(usize, f64)>,
    scan_entries_s_threaded: Vec<(usize, f64)>,
    mix100_ops_s: Vec<(char, f64)>,
    /// The second mix family (`MIX100S`), on the store the first and the
    /// threaded scans after it leave.
    mix100s_ops_s: Vec<(char, f64)>,
    /// YCSB's workloads, one operation a commit (`ycsb`).
    ycsb1_ops_s: Vec<(char, f64)>,
    /// The threaded scans again on the store the mixes leave, where the
    /// keys they updated and inserted are unsealed: (threads, aggregate
    /// throughput).
    scan_mixed_threaded: Vec<(usize, f64)>,
    /// The threaded mixes (`THREADED`): (name, threads, aggregate
    /// operations a second). Absent from a pass taken before them.
    #[serde(default)]
    mix_threaded: Vec<(String, usize, f64)>,
    /// What the engine says it did, rather than how fast; see
    /// `Engine::counters`. Owned names, since a pass crosses a process
    /// boundary as JSON (`pass_in_child`).
    counters: Vec<(String, f64)>,
    /// The phases the run's limit cut (`cut::take`): the phase, the
    /// operations it made, its count and its seconds. Absent from a pass
    /// made before the limit.
    #[serde(default)]
    cut: Vec<(String, u64, u64, f64)>,
    /// A bounded pass's counts around each timed phase (`PhaseCounts`):
    /// the phase's workload, the suffix its quantities carry (`_3t`,
    /// `_upd10pct`, or none), and the counts. Empty unbounded.
    phase_counts: Vec<(String, String, PhaseCounts)>,
    /// Every timed phase's operations (`Counting::ops`), in the row under
    /// the phase's workload as `ops` with the phase's suffix.
    #[serde(default)]
    phase_ops: Vec<(String, String, u64)>,
    /// Every timed phase's seconds (`Counting::secs`), in the row under the
    /// phase's workload as `secs` with the phase's suffix: what the gate
    /// holds to the minimum a pass lasts (`MIN_PASS_SECS`). Absent from a
    /// pass made before it.
    #[serde(default)]
    phase_secs: Vec<(String, String, f64)>,
    /// Every timed phase's CPU an operation (`Counting::cpu`), in the row
    /// under the phase's workload as `CPU_PER_OP` with the phase's suffix.
    /// Absent from a pass made before it.
    #[serde(default)]
    phase_cpu: Vec<(String, String, f64)>,
    /// Under a bound, what the pass's group held at its start and the
    /// pass's own resident bytes then, read by its process before anything
    /// else (`one_pass_child`): the audit that the pass was given its bound
    /// whole, recorded in the row (`AUDIT_WORKLOAD`) and checked against
    /// `AUDIT_START_BYTES` by the run.
    #[serde(default)]
    bound_start_bytes: Option<u64>,
    #[serde(default)]
    start_process_bytes: Option<u64>,
    /// Under a bound, the least room the groups above the pass's left it at
    /// its start (`Bound::room_above`), `None` where none above is limited:
    /// recorded in the row with the two above and held against the bound by
    /// the run (`room_note`).
    #[serde(default)]
    bound_room_above: Option<u64>,
    /// The recovery workloads' readings: the open and the first read of
    /// the store a killed process left after the ordered load's batches,
    /// and after the shuffled load's (`recover_store`). None where the
    /// pass left them out. Boxed, so that a pass's result stays the size
    /// it is passed around at.
    #[serde(default)]
    recovered: Option<Box<[Recovered; 2]>>,
    /// What a snapshot held across a rewrite of the store kept
    /// (`snapshot_hold`): its bytes on disk and the process's anonymous
    /// bytes, each per byte stored. None where the lag sweep did not run,
    /// under a bound, and for an arm with no snapshot to hold.
    #[serde(default)]
    snapshot_held: Option<SnapshotHeld>,
    /// Under a bound, the heaps the allocator had made by the pass's end
    /// (`malloc_heaps`): recorded in the row's audit, the count that says an
    /// arm of RocksDB's had one (`engines::heaps`).
    #[serde(default)]
    malloc_heaps: Option<u64>,
    /// The ordered load's records the engine took by its append verb, per
    /// record loaded (LMDB's `MDB_APPEND`), none for an engine without
    /// one: recorded in the row's audit, the count that the verb fired.
    #[serde(default)]
    appended_per_record: Option<f64>,
    /// The levels of the loaded store's tree that hold a file and its files
    /// below level 0, for RocksDB (`Engine::sst_levels`): recorded in the
    /// row's audit, the second the count that says the store compacted
    /// before its reads.
    #[serde(default)]
    sst_levels: Option<(u64, u64)>,
    /// The capacity of the engine's own block cache, for RocksDB
    /// (`Engine::block_cache_bytes`): recorded in the row's audit, the
    /// count that says it was sized from the bound.
    #[serde(default)]
    block_cache: Option<u64>,
    /// The microseconds the engine held the ordered load's writes back,
    /// and the shuffled load's, for an engine that throttles its writers
    /// (`Engine::write_stall_us`, RocksDB): recorded in the row's audit,
    /// the count that says no timed write waited on the engine's flushes.
    #[serde(default)]
    load_stall_us: Option<u64>,
    #[serde(default)]
    shuffled_stall_us: Option<u64>,
    /// The write buffer the ordered load's store was opened under, as the
    /// engine records it (`Engine::write_buffer_bytes`, RocksDB).
    #[serde(default)]
    write_buffer: Option<u64>,
    /// The entries the loaded store holds in memory rather than in its
    /// table files once its `sync` returns (`Engine::memtable_entries`,
    /// RocksDB): the count that says its reads are answered by the tables.
    #[serde(default)]
    memtable_entries: Option<u64>,
    /// The engine's background work still running where each load's
    /// `sync` returned (`Engine::background`), the ordered load's and the
    /// shuffled load's: recorded in the row's audit, a record of what the
    /// load's cell did not wait for, which the gate judges none of.
    #[serde(default)]
    load_background: Vec<(String, u64)>,
    #[serde(default)]
    shuffled_background: Vec<(String, u64)>,
    /// The background work standing where the store's bytes on disk are
    /// read, after the read pass (`Engine::background`).
    #[serde(default)]
    read_background: Vec<(String, u64)>,
    /// The tails of a commit through each load, microseconds: the p99 of
    /// the ordered load's commits and of the shuffled load's, NaN where
    /// the load did not run. Absent from a pass taken before them.
    #[serde(with = "nan_null", default = "nan")]
    load_commit_p99_us: f64,
    /// The commits each load's tail was taken over (`Tail::n`), in the
    /// row as the load's `commits`: what quantile the tail can hold.
    #[serde(default)]
    load_commits: Option<u64>,
    #[serde(default)]
    shuffled_commits: Option<u64>,
    #[serde(with = "nan_null", default = "nan")]
    shuffled_commit_p99_us: f64,
    /// The tails beside the segment work (`beside_rewrite`), none where the
    /// pass left them out.
    #[serde(default)]
    beside: Option<Beside>,
    /// The same at each offered rate (`beside_paced`), empty where the
    /// pass left them out.
    #[serde(default)]
    beside_paced: Vec<BesidePaced>,
    /// Keys of several values (`multi`) and the held-out workload, none
    /// where the pass left them out.
    #[serde(default)]
    multi: Option<Multi>,
    /// The ordered load written as puts (`LOAD_PUT_WORKLOAD`), its rate and
    /// its commits' tail, none where the pass left it out.
    #[serde(default)]
    load_put: Option<LoadPut>,
    /// The reads of keys that are not there (`absent`): (threads, reads a
    /// second).
    #[serde(default)]
    absent_s: Vec<(usize, f64)>,
    /// What the arm held in memory (`with_memory`).
    #[serde(default)]
    memory: Option<Memory>,
    /// The memory pass's kill under the bound, whose pass stands.
    #[serde(default)]
    memory_kill: Option<Kill>,
    #[serde(default)]
    heldout: Option<Multi>,
    /// Under a bound, the store's ratio to it and the divisor its read
    /// passes took (`Plan::at_rung`), recorded in the row's audit.
    #[serde(default)]
    store_to_bound: Option<f64>,
    #[serde(default)]
    ops_div: Option<u64>,
}

/// What a read and a commit cost while the store rewrites itself
/// (`beside_rewrite`): the reads' count, their rate and their p50, p99
/// and p99.9, the commits' p99 and p99.9, in microseconds, and the
/// updates' rate.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Beside {
    /// The store's own rewrites inside the window (`Engine::rewrites`):
    /// supdb's seals and merges, RocksDB's flushes and compactions; none
    /// for an engine that rewrites nothing in the background. Zero says
    /// the tails were of a store that did not rewrite itself.
    #[serde(default)]
    rewrites: Option<u64>,
    reads: u64,
    commits: u64,
    #[serde(default)]
    updates: u64,
    /// The bytes the store's device wrote for a byte of the updates', the
    /// merges they owe among them: updates of every key once in a random
    /// order. None where the pass did not count them.
    #[serde(default)]
    device_bpb: Option<f64>,
    reads_s: f64,
    read_p50_us: f64,
    read_p99_us: f64,
    read_p999_us: f64,
    commit_p99_us: f64,
    commit_p999_us: f64,
    updates_s: f64,
    /// The rewrite's seconds, the window both rates are of: what the
    /// minimum is held to (`stretch`). Absent from a pass made before it.
    #[serde(default)]
    secs: f64,
    /// The device bytes and major faults of the pass's own two threads,
    /// where the kernel counts a thread's.
    #[serde(default)]
    own: Option<(u64, u64)>,
}

impl Beside {
    /// The quantities as the row names them, under `BESIDE_WORKLOAD`.
    fn quantities(&self) -> Vec<(&'static str, f64)> {
        let bytes = self.device_bpb.map(|x| ("device_bytes_per_byte", x));
        [
            ("reads", self.reads as f64),
            ("commits", self.commits as f64),
            ("reads_per_s", self.reads_s),
            ("p50_us", self.read_p50_us),
            ("p99_us", self.read_p99_us),
            ("p999_us", self.read_p999_us),
            ("commit_p99_us", self.commit_p99_us),
            ("commit_p999_us", self.commit_p999_us),
            ("updates_per_s", self.updates_s),
        ]
        .into_iter()
        .chain(bytes)
        .collect()
    }
}

/// `Beside` with its updates offered at a rate (`BESIDE_RATES`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct BesidePaced {
    /// Updates a second.
    offered: u64,
    got: Beside,
}

impl BesidePaced {
    fn workload(&self) -> &'static str {
        let named = BESIDE_RATES.iter().find(|o| o.rate == self.offered);
        named.map_or("beside-unnamed", |o| o.workload)
    }

    /// Whether the arm took the rate it was offered. One that did not read
    /// beside fewer updates than the others, which is another cell.
    fn held(&self) -> bool {
        held_rate(self.offered, self.got.updates_s)
    }

    /// The quantities as the row names them under `workload`: of an arm
    /// that did not hold the rate, the updates it made alone.
    fn cells(&self) -> Vec<(&'static str, f64)> {
        let held = self.held();
        let mut cells = self.got.quantities();
        cells.retain(|(q, _)| held || *q == "updates_per_s");
        cells
    }

    /// What the row is without, and why (`Row::left_out`): none of an arm
    /// that held the rate.
    fn left_out(&self) -> Option<(String, String)> {
        (!self.held()).then(|| {
            (
                format!("{} reads, tails and bytes read", self.workload()),
                format!(
                    "it took {:.0} updates a second of the {} offered",
                    self.got.updates_s, self.offered
                ),
            )
        })
    }
}

/// The `snapshot-hold` cell's two quantities (`snapshot_hold`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SnapshotHeld {
    disk: Kept,
    memory: Kept,
}

/// What a snapshot kept of one quantity, in bytes a byte stored, or why the
/// pass cannot say.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
enum Kept {
    Bytes(f64),
    /// The controls never agreed.
    Apart,
    /// It read under nothing by more than the controls agree to.
    UnderNothing,
    /// The files the store removed were still being given back when they were
    /// counted (`held_still`).
    GivingBack,
}

impl Kept {
    fn why_not(self) -> Option<&'static str> {
        match self {
            Kept::Bytes(_) => None,
            Kept::Apart => Some("the last two rewrites with nothing held grew it apart"),
            Kept::UnderNothing => Some("the snapshot kept less than nothing"),
            Kept::GivingBack => Some("still giving files back"),
        }
    }
}

impl SnapshotHeld {
    /// The two as the row names them, under `SNAPSHOT_HOLD`.
    fn both(&self) -> [(&'static str, Kept); 2] {
        [
            ("kept_disk_bytes_per_byte", self.disk),
            ("kept_memory_bytes_per_byte", self.memory),
        ]
    }

    /// Those the pass could say.
    fn quantities(&self) -> impl Iterator<Item = (&'static str, f64)> {
        self.both().into_iter().filter_map(|(q, kept)| match kept {
            Kept::Bytes(x) => Some((q, x)),
            _ => None,
        })
    }

    /// Those it could not, each with why, which the row carries
    /// (`Row::left_out`).
    fn left_out(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.both()
            .into_iter()
            .filter_map(|(q, kept)| Some((q, kept.why_not()?)))
    }
}

/// What one recovery read (`recover_store`): the open of a store its
/// writer was killed over, and the first point read through it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Recovered {
    /// Milliseconds from the open's call to its return: whatever the
    /// engine does to make the store it finds the store that was
    /// acknowledged.
    open_ms: f64,
    /// Microseconds of the first point read through the opened store, of
    /// the last key the dead process committed; none where the store did
    /// not hold that key, a buffered arm's whose last batches went with
    /// the process, since a miss is not the read the hits are.
    first_read_us: Option<f64>,
    /// A buffered arm's alone: the batches the dead process had been
    /// acknowledged that the opened store does not hold, the newest of
    /// them. A durable arm that lost one fails the pass instead.
    unrecovered_batches: Option<u64>,
    /// The recovered store closed and opened again cold under the arm's
    /// own options (`cold_open`): none off Linux, where no file is
    /// dropped from the page cache. Absent from a ledger written before
    /// it.
    #[serde(default)]
    cold: Option<ColdOpen>,
    /// The same for a supdb arm with the check of the key sections off
    /// (`Options::key_check` at `KeyCheck::Never`), the arm's other options
    /// as they are; none for a comparator, which has no such check.
    #[serde(default)]
    cold_noverify: Option<ColdOpen>,
    /// The same for a supdb arm with the key sections checked at a piece's
    /// first read (`KeyCheck::AtFirstRead`); none for a comparator.
    #[serde(default)]
    cold_firstread: Option<ColdOpen>,
    /// A supdb arm's alone, what its open replayed (`engines::Replayed`):
    /// the log's bytes, the live table's, and the seal threshold the
    /// reopened store holds its table to. Absent from a ledger written
    /// before it.
    #[serde(default)]
    replayed: Option<[u64; 3]>,
}

/// One cold open (`cold_open`): its wall, the bytes the process read
/// from the device while it ran, and the first point read through the
/// store it opened, timed on its own.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ColdOpen {
    ms: f64,
    read_bytes: u64,
    /// Microseconds of the read of the last key committed, the first the
    /// opened store serves, while whatever the open left to its upkeep
    /// runs beside it. Absent from a ledger written before it.
    #[serde(default)]
    first_read_us: Option<f64>,
}

/// The quantities of what a recovery's open replayed (`Recovered::replayed`).
const REPLAYED: [&str; 3] = [
    "replayed_log_bytes",
    "replayed_table_bytes",
    "seal_threshold_bytes",
];

impl Recovered {
    /// What the open replayed, by quantity, where the engine says.
    fn replayed_quantities(&self) -> impl Iterator<Item = (&'static str, u64)> {
        self.replayed
            .into_iter()
            .flat_map(|r| REPLAYED.into_iter().zip(r))
    }

    /// The cold opens this recovery took, each with the check of the key
    /// sections it was taken under: the arm's own (`None`) or the one named.
    fn colds(&self) -> impl Iterator<Item = (Option<supdb::KeyCheck>, &ColdOpen)> {
        [
            (None, &self.cold),
            (Some(supdb::KeyCheck::Never), &self.cold_noverify),
            (Some(supdb::KeyCheck::AtFirstRead), &self.cold_firstread),
        ]
        .into_iter()
        .filter_map(|(q, c)| c.as_ref().map(|c| (q, c)))
    }
}

/// The quantities of a cold open, its time, its bytes and its first read:
/// under the arm's own options, with the check of the key sections off, or
/// with it made at a piece's first read.
fn cold_quantities(check: Option<supdb::KeyCheck>) -> (&'static str, &'static str, &'static str) {
    match check {
        None | Some(supdb::KeyCheck::AtOpen) => (
            "cold_open_ms",
            "cold_open_read_bytes",
            "cold_open_first_read_us",
        ),
        Some(supdb::KeyCheck::Never) => (
            "cold_open_noverify_ms",
            "cold_open_noverify_read_bytes",
            "cold_open_noverify_first_read_us",
        ),
        Some(supdb::KeyCheck::AtFirstRead) => (
            "cold_open_firstread_ms",
            "cold_open_firstread_read_bytes",
            "cold_open_firstread_first_read_us",
        ),
    }
}

impl OnePass {
    /// The counts around each phase but those of a rate the arm did not
    /// hold, which are of reads beside fewer updates.
    fn counts_kept(&self) -> impl Iterator<Item = &(String, String, PhaseCounts)> {
        self.phase_counts.iter().filter(|(w, ..)| {
            let mut paced = self.beside_paced.iter();
            !paced.any(|p| p.workload() == w && !p.held())
        })
    }

    /// The recovery workloads' readings by workload, or none where the
    /// pass left them out.
    fn recoveries(&self) -> impl Iterator<Item = (&'static str, &Recovered)> {
        [RECOVER, RECOVER_SHUFFLED]
            .into_iter()
            .zip(self.recovered.iter().flat_map(|r| r.iter()))
    }

    /// Every quantity of the pass under one name, for `ab` to pair. A
    /// phase the plan's passes left out is a NaN here and is skipped, so
    /// a pairing over a subset pairs the subset.
    fn flat(&self) -> Vec<(String, f64)> {
        let mut v = vec![
            ("prime us_per_page".into(), self.prime_us_per_page),
            ("load ops_per_s".into(), self.load_ops_s),
            ("load device_bytes_per_byte".into(), self.load_bpb),
            ("load handed_bytes_per_byte".into(), self.load_handed_bpb),
            ("load fs_bytes_per_byte".into(), self.load_fs_bpb),
            ("load bytes_on_disk_per_byte".into(), self.disk_bpb),
            ("load-shuffled ops_per_s".into(), self.shuffled_ops_s),
            (
                "load-shuffled device_bytes_per_byte".into(),
                self.shuffled_bpb,
            ),
            ("read reads_per_s_1t".into(), self.reads_s),
            (format!("{READ_LATENCY} p99_us"), self.p99_us),
            ("scan entries_per_s".into(), self.scan_entries_s),
            (format!("{COLD_WORKLOAD} reads_per_s"), self.read_cold_s),
        ];
        v.retain(|(_, x)| !x.is_nan());
        if let Some(b) = self.bound_start_bytes {
            v.push((format!("{AUDIT_WORKLOAD} group_bytes"), b as f64));
        }
        if let Some(b) = self.start_process_bytes {
            v.push((format!("{AUDIT_WORKLOAD} process_bytes"), b as f64));
        }
        if let Some(b) = self.bound_room_above {
            v.push((format!("{AUDIT_WORKLOAD} room_above_bytes"), b as f64));
        }
        if let Some(n) = self.malloc_heaps {
            v.push((format!("{AUDIT_WORKLOAD} {MALLOC_HEAPS}"), n as f64));
        }
        if let Some(a) = self.appended_per_record {
            v.push((format!("{AUDIT_WORKLOAD} appended_per_record"), a));
        }
        if let Some(c) = self.block_cache {
            v.push((format!("{AUDIT_WORKLOAD} block_cache_bytes"), c as f64));
        }
        if let Some(r) = self.store_to_bound {
            v.push((format!("{AUDIT_WORKLOAD} store_to_bound"), r));
        }
        for (prefix, bg) in [
            ("load", &self.load_background),
            ("shuffled", &self.shuffled_background),
            ("read", &self.read_background),
        ] {
            for (name, x) in bg {
                v.push((format!("{AUDIT_WORKLOAD} {prefix}_{name}"), *x as f64));
            }
        }
        for (q, x) in [
            ("load_stall_us", self.load_stall_us),
            ("shuffled_stall_us", self.shuffled_stall_us),
            ("write_buffer_bytes", self.write_buffer),
            ("memtable_entries", self.memtable_entries),
        ] {
            if let Some(x) = x {
                v.push((format!("{AUDIT_WORKLOAD} {q}"), x as f64));
            }
        }
        if let Some(d) = self.ops_div {
            v.push((format!("{AUDIT_WORKLOAD} ops_div"), d as f64));
        }
        if let Some((l, b)) = self.sst_levels {
            v.push((format!("{AUDIT_WORKLOAD} sst_levels"), l as f64));
            v.push((format!("{AUDIT_WORKLOAD} sst_files_below_l0"), b as f64));
        }
        for (q, x) in [
            ("load commit_p99_us", self.load_commit_p99_us),
            ("load-shuffled commit_p99_us", self.shuffled_commit_p99_us),
            (
                "load commits",
                self.load_commits.map_or(f64::NAN, |n| n as f64),
            ),
            (
                "load-shuffled commits",
                self.shuffled_commits.map_or(f64::NAN, |n| n as f64),
            ),
        ] {
            if !x.is_nan() {
                v.push((q.into(), x));
            }
        }
        for (q, x) in self.beside.iter().flat_map(Beside::quantities) {
            v.push((format!("{BESIDE_WORKLOAD} {q}"), x));
        }
        for p in &self.beside_paced {
            for (q, x) in p.cells() {
                v.push((format!("{} {q}", p.workload()), x));
            }
        }
        if let Some(p) = &self.load_put {
            let w = LOAD_PUT_WORKLOAD;
            v.push((format!("{w} ops_per_s"), p.ops_s));
            v.push((format!("{w} commit_p99_us"), p.commit_p99_us));
            v.push((format!("{w} commits"), p.commits as f64));
        }
        for (t, x) in &self.absent_s {
            v.push((format!("{} reads_per_s_{t}t", absent::WORKLOAD), *x));
        }
        for (q, x) in self.memory.iter().flat_map(Memory::quantities) {
            v.push((format!("{} {q}", memory::WORKLOAD), x));
        }
        for (w, m) in [
            (MULTI_WORKLOAD, &self.multi),
            (HELDOUT_WORKLOAD, &self.heldout),
        ] {
            if let Some(m) = m {
                v.push((format!("{w} ops_per_s"), m.appends_s));
                v.push((format!("{w} reads_per_s_1t"), m.reads_s));
                v.push((format!("{} p99_us", latency_phase(w)), m.read_p99_us));
            }
        }
        for (pct, x) in &self.scan_lag {
            v.push((format!("scan-lag entries_per_s{}", lag_suffix(*pct)), *x));
        }
        for (pct, x) in &self.burst_lag {
            v.push((format!("scan-lag updates_per_s{}", lag_suffix(*pct)), *x));
        }
        for (t, x) in &self.reads_s_threaded {
            v.push((format!("read reads_per_s_{t}t"), *x));
        }
        for (t, x) in &self.scan_entries_s_threaded {
            v.push((format!("scan entries_per_s_{t}t"), *x));
        }
        for (t, x) in &self.scan_mixed_threaded {
            v.push((format!("scan-mixed entries_per_s_{t}t"), *x));
        }
        // The threaded writers' mixes, named as their row's quantities are
        // (`pass_measurements`), which a pairing left out while every row
        // carried them.
        for (name, t, x) in &self.mix_threaded {
            v.push((
                format!("threads-{name} {}", threaded_quantity("ops_per_s", *t)),
                *x,
            ));
        }
        for (c, x) in &self.mix100_ops_s {
            v.push((format!("mix100-{c} ops_per_s"), *x));
        }
        for (c, x) in &self.mix100s_ops_s {
            v.push((format!("mix100s-{c} ops_per_s"), *x));
        }
        for (c, x) in &self.ycsb1_ops_s {
            v.push((format!("{}-{c} ops_per_s", ycsb::FAMILY), *x));
        }
        if let Some(h) = self.snapshot_held {
            for (q, x) in h.quantities() {
                v.push((format!("{SNAPSHOT_HOLD} {q}"), x));
            }
        }
        for (workload, r) in self.recoveries() {
            v.push((format!("{workload} open_ms"), r.open_ms));
            if let Some(us) = r.first_read_us {
                v.push((format!("{workload} first_read_us"), us));
            }
            if let Some(n) = r.unrecovered_batches {
                v.push((format!("{workload} unrecovered_batches"), n as f64));
            }
            for (q, c) in r.colds() {
                let (ms, by, first) = cold_quantities(q);
                v.push((format!("{workload} {ms}"), c.ms));
                v.push((format!("{workload} {by}"), c.read_bytes as f64));
                if let Some(us) = c.first_read_us {
                    v.push((format!("{workload} {first}"), us));
                }
            }
            for (q, x) in r.replayed_quantities() {
                v.push((format!("{workload} {q}"), x as f64));
            }
        }
        for (n, x) in &self.counters {
            v.push((format!("count {n}"), *x));
        }
        for (workload, suffix, c) in self.counts_kept() {
            for (base, x) in c.each() {
                if let Some(x) = x {
                    v.push((format!("{workload} {base}{suffix}"), x));
                }
            }
        }
        for (workload, suffix, n) in &self.phase_ops {
            v.push((format!("{workload} ops{suffix}"), *n as f64));
        }
        for (workload, suffix, x) in &self.phase_secs {
            v.push((format!("{workload} secs{suffix}"), *x));
        }
        for (workload, suffix, x) in &self.phase_cpu {
            v.push((format!("{workload} {CPU_PER_OP}{suffix}"), *x));
        }
        v
    }

    /// The pass line's self-check: one word a phase with the three raw
    /// counts it was judged on (the threads' device bytes, their major
    /// faults, the group's refaults), or nothing for an unbounded pass.
    fn counts_verdicts(&self) -> String {
        if self.phase_counts.is_empty() {
            return String::new();
        }
        let words: Vec<String> = self
            .phase_counts
            .iter()
            .map(|(w, suffix, c)| {
                format!(
                    "{w}{suffix} {} ({}B/{}mf/{}rf)",
                    if c.plausible { "ok" } else { "odd" },
                    c.own_read,
                    c.own_majflt,
                    c.refaults
                )
            })
            .collect();
        format!("  counts {}", words.join(", "))
    }
}

/// The counts a bounded row records around one timed phase, per
/// operation of the phase (`COUNTS`), from readings taken before its
/// first operation and after its last and never between. A phase that
/// builds its store (`repeat_until_min`) is read from before the first
/// build to after the last, the pool's priming, the opens and what closed
/// a build before the next among its counts.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct PhaseCounts {
    /// The operating threads' own device bytes read, from each thread's
    /// `/proc/thread-self/io`.
    read_bytes_per_op: f64,
    /// The operating threads' own major faults, from each thread's
    /// `/proc/thread-self/stat`.
    majfaults_per_op: f64,
    /// The whole process's device bytes read less the operating threads':
    /// the merges' streaming and a comparator's background jobs, and, for
    /// a threaded phase, the readers' opening before their release, named
    /// rather than blended into the readers'.
    bg_read_bytes_per_op: f64,
    /// The group's `workingset_refault_file`, which is every thread's.
    refaults_per_op: f64,
    /// The device's read ticks over its read I/Os across the phase,
    /// device-wide; none where the device's stat file is unreadable.
    read_us_per_io: Option<f64>,
    /// `read_bytes / 4096 >= majfaults >= refaults`: every major fault
    /// read at least a page from the device, and a refault is a major
    /// fault of a page the group had and lost. A phase that fails it has
    /// a count that is not what its name says, and the pass line says so.
    plausible: bool,
    /// The three raw counts the check was made on -- the operating
    /// threads' device bytes, their major faults and the group's refaults
    /// over the phase -- printed beside the verdict so a reader of the
    /// pass line sees what was judged.
    own_read: u64,
    own_majflt: u64,
    refaults: u64,
}

impl PhaseCounts {
    /// Each count under its base name, in `COUNTS` order.
    fn each(&self) -> [(&'static str, Option<f64>); 5] {
        [
            (COUNTS[0].0, Some(self.read_bytes_per_op)),
            (COUNTS[1].0, Some(self.majfaults_per_op)),
            (COUNTS[2].0, Some(self.bg_read_bytes_per_op)),
            (COUNTS[3].0, Some(self.refaults_per_op)),
            (COUNTS[4].0, self.read_us_per_io),
        ]
    }
}

/// One reading of everything a phase's counts are deltas of.
struct CountSnap {
    /// The whole process's device bytes.
    process: IoCounters,
    /// This thread's own device bytes and major faults, which are the
    /// operating thread's for a single-threaded phase.
    own_read: u64,
    own_majflt: u64,
    /// The group's refaults.
    refaults: u64,
    /// The device's (read I/Os, read ticks in ms), where readable.
    dev: Option<(u64, u64)>,
}

/// What a pass in a process of its own leaves for its parent: the last
/// phase it finished, with what the group held at that phase's end, in a
/// file beside the store (`<dir>.phase`), rewritten at every phase's end,
/// so that a pass the bound's kill takes is placed by the phase after the
/// one recorded (`Kill::after_phase`). And the seam a test kills a pass
/// with: `SUPDB_BENCH_KILL_AFTER=<arm>:<phase>[:<rep>]` sends the pass
/// SIGKILL once that phase is recorded, the kill the bound would make,
/// chosen rather than waited for (`one_pass_child` reads it).
pub struct PhaseTrace {
    file: PathBuf,
    kill_after: Option<String>,
}

pub const KILL_AFTER: &str = "SUPDB_BENCH_KILL_AFTER";

impl PhaseTrace {
    /// The trace for the pass of `arm`, rep `rep`, whose store is `dir`;
    /// `seam` is the kill seam's value, if set.
    pub(crate) fn new(dir: &Path, arm: &str, rep: usize, seam: Option<&str>) -> PhaseTrace {
        let kill_after = seam.and_then(|v| {
            let mut it = v.splitn(3, ':');
            let (a, phase, r) = (it.next()?, it.next()?, it.next());
            let rep_matches = match r {
                Some(r) => r.parse::<usize>().ok() == Some(rep),
                None => true,
            };
            (a == arm && rep_matches).then(|| phase.to_string())
        });
        PhaseTrace {
            file: PathBuf::from(format!("{}.phase", dir.display())),
            kill_after,
        }
    }

    /// The phase just finished, left for the parent, and the seam's kill
    /// after it.
    pub(crate) fn mark(&self, phase: String, bound: Option<&Bound>) {
        let stat = bound.and_then(|b| b.stat().ok());
        let killed = self.kill_after.as_ref() == Some(&phase);
        let mark = PhaseMark::of(phase, stat);
        if let Ok(text) = serde_json::to_string(&mark) {
            let _ = std::fs::write(&self.file, text);
        }
        if killed {
            // SAFETY: a signal to this process itself.
            unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
        }
    }

    /// The parent's side: the mark the pass left, if any, and the file
    /// gone with it.
    pub(crate) fn take(dir: &Path) -> Option<PhaseMark> {
        let file = PathBuf::from(format!("{}.phase", dir.display()));
        let text = std::fs::read_to_string(&file).ok();
        let _ = std::fs::remove_file(&file);
        serde_json::from_str(&text?).ok()
    }
}

/// `bound::for_memory`, or a kill the seam makes in the limit's place
/// (`KILL_AFTER`).
pub(crate) fn killed_for_memory(before: Option<u64>, after: Option<u64>) -> bool {
    std::env::var_os(KILL_AFTER).is_some() || crate::bound::for_memory(before, after)
}

/// The phase a pass last finished, with the group's `rss`, `cache` and
/// `shmem` at its end where the pass was bounded.
#[derive(Serialize, Deserialize)]
pub(crate) struct PhaseMark {
    pub phase: String,
    pub rss_bytes: Option<u64>,
    pub cache_bytes: Option<u64>,
    pub shared_bytes: Option<u64>,
}

impl PhaseMark {
    fn of(phase: String, stat: Option<BoundStat>) -> PhaseMark {
        PhaseMark {
            phase,
            rss_bytes: stat.map(|s| s.rss),
            cache_bytes: stat.map(|s| s.cache),
            shared_bytes: stat.map(|s| s.shmem),
        }
    }
}

/// Takes the readings around a bounded pass's phases, and nothing for
/// an unbounded one, and the device's writes across the ordered load in
/// either. The device is the one the store's directory is on
/// (`env::DeviceWrites`), or none: a device that is not the store's
/// counts somebody else's requests.
struct Counting<'a> {
    bound: Option<&'a Bound>,
    /// The store's directory, which the load's reading syncs.
    store_dir: PathBuf,
    /// The store's device's write counter, wherever it can be read.
    store_dev: Option<env::DeviceWrites>,
    /// The store's device's `stat`, bounded alone: the phases' read
    /// counts.
    dev_stat: Option<PathBuf>,
    out: Vec<(String, String, PhaseCounts)>,
    /// Every timed phase's operations, bounded or not: what the phase did,
    /// so a cell of a phase that did nothing is told from a fast one.
    ops: Vec<(String, String, u64)>,
    /// Every timed phase's seconds, bounded or not: what the gate holds to
    /// the minimum a pass lasts (`MIN_PASS_SECS`).
    secs: Vec<(String, String, f64)>,
    /// Every timed phase's CPU an operation (`CPU_PER_OP`), bounded or not.
    cpu: Vec<(String, String, f64)>,
    /// The process's CPU where the phase in hand began (`start_cpu`), taken
    /// by its end.
    cpu_at: std::cell::Cell<Option<u64>>,
    /// The CPU spent in the timed parts of the phase in hand (`spent`),
    /// where it named any.
    cpu_in: std::cell::Cell<Option<u64>>,
    trace: Option<PhaseTrace>,
}

impl<'a> Counting<'a> {
    /// Bounded, the three counters a phase's counts are read from are
    /// probed once here (`probe_counts`), so a file or a field that is
    /// missing refuses the pass by name before anything is measured
    /// rather than recording a zero that reads as a store that never
    /// left the cache. Unbounded, none of them is read at all.
    fn new(
        bound: Option<&'a Bound>,
        dir: &Path,
        trace: Option<PhaseTrace>,
    ) -> Result<Counting<'a>, String> {
        if let Some(b) = bound {
            probe_counts(b)?;
        }
        let store_dev = env::DeviceWrites::of(dir);
        let dev_stat = bound
            .and_then(|_| env::device_stat_of(dir))
            .filter(|p| dev_read_stat(p).is_some());
        Ok(Counting {
            bound,
            store_dir: dir.to_path_buf(),
            store_dev,
            dev_stat,
            out: Vec::new(),
            ops: Vec::new(),
            secs: Vec::new(),
            cpu: Vec::new(),
            cpu_at: std::cell::Cell::new(None),
            cpu_in: std::cell::Cell::new(None),
            trace,
        })
    }

    /// The phase just finished, left for the parent (`PhaseTrace`), and
    /// the seam's kill after it.
    fn mark(&self, workload: &str, suffix: &str) {
        if let Some(t) = &self.trace {
            t.mark(format!("{workload}{suffix}"), self.bound);
        }
    }

    /// The process's CPU so far, in microseconds, less what a duet's sides
    /// spun waiting for each other.
    fn cpu_now() -> u64 {
        process_cpu_us().saturating_sub(crate::duet::spun_us())
    }

    /// Starts the phase's CPU: what `begin` does, for a phase no count is
    /// read around.
    fn start_cpu(&self) {
        #[cfg(test)]
        CPU_STARTS.with(|c| c.set(c.get() + 1));
        self.cpu_in.set(None);
        self.cpu_at.set(Some(Self::cpu_now()));
    }

    /// `work`, a timed part of the phase in hand: the phase's CPU is what
    /// its parts spent, together, and nothing between them. A phase that
    /// builds a store primes a pool, opens the store and drops the one
    /// before it beside every build (`repeat_until_min`), none of it in the
    /// phase's seconds.
    fn spent<T>(&self, work: impl FnOnce() -> T) -> T {
        let at = Self::cpu_now();
        let got = work();
        let us = Self::cpu_now().saturating_sub(at);
        self.cpu_in.set(Some(self.cpu_in.get().unwrap_or(0) + us));
        got
    }

    /// The readings before a phase's first operation, or none unbounded.
    /// A counter that cannot be read after the probe leaves the phase
    /// uncounted, never counted as zero.
    fn begin(&self) -> Option<CountSnap> {
        self.start_cpu();
        let bound = self.bound?;
        Some(CountSnap {
            process: IoCounters::read_now(),
            own_read: thread_read_bytes()?,
            own_majflt: majflt_self()?,
            refaults: bound.stat().ok()?.workingset_refault_file,
            dev: self.dev_stat.as_deref().and_then(dev_read_stat),
        })
    }

    /// The readings after a phase's last operation, against `begun`, over
    /// `ops` operations in `secs` seconds; `workers` is the operating
    /// threads' own (device bytes, major faults) summed where the phase ran
    /// on threads of its own, and this thread's delta otherwise.
    #[allow(clippy::too_many_arguments)]
    fn end(
        &mut self,
        begun: Option<CountSnap>,
        workload: &str,
        suffix: &str,
        workers: Option<(u64, u64)>,
        ops: u64,
        secs: f64,
    ) {
        // First, so that nothing read or written below is the phase's.
        if let (Some(at), true) = (self.cpu_at.take(), ops > 0 && cpu_is_of_ops(workload)) {
            let us = self
                .cpu_in
                .get()
                .unwrap_or_else(|| Self::cpu_now().saturating_sub(at));
            self.cpu.push((
                workload.to_string(),
                suffix.to_string(),
                us as f64 / ops as f64,
            ));
        }
        self.mark(workload, suffix);
        self.ops
            .push((workload.to_string(), suffix.to_string(), ops));
        self.secs
            .push((workload.to_string(), suffix.to_string(), secs));
        let (Some(b), Some(bound)) = (begun, self.bound) else {
            return;
        };
        let process = IoCounters::read_now().since(&b.process).read_bytes;
        let own = match workers {
            Some(w) => Some(w),
            None => match (thread_read_bytes(), majflt_self()) {
                (Some(r), Some(m)) => {
                    Some((r.saturating_sub(b.own_read), m.saturating_sub(b.own_majflt)))
                }
                _ => None,
            },
        };
        let (Some((own_read, own_majflt)), Ok(stat)) = (own, bound.stat()) else {
            return;
        };
        let refaults = stat.workingset_refault_file.saturating_sub(b.refaults);
        let per = |n: u64| n as f64 / ops.max(1) as f64;
        let read_us_per_io = match (b.dev, self.dev_stat.as_deref().and_then(dev_read_stat)) {
            (Some((ios0, ticks0)), Some((ios1, ticks1))) if ios1 > ios0 => {
                Some((ticks1.saturating_sub(ticks0) * 1000) as f64 / (ios1 - ios0) as f64)
            }
            _ => None,
        };
        self.out.push((
            workload.to_string(),
            suffix.to_string(),
            PhaseCounts {
                read_bytes_per_op: per(own_read),
                majfaults_per_op: per(own_majflt),
                bg_read_bytes_per_op: per(process.saturating_sub(own_read)),
                refaults_per_op: per(refaults),
                read_us_per_io,
                plausible: own_read / 4096 >= own_majflt && own_majflt >= refaults,
                own_read,
                own_majflt,
                refaults,
            },
        ));
    }
}

/// The refusals for a thread's own counters, named by the file.
const THREAD_IO_MISSING: &str = "/proc/thread-self/io has no read_bytes field or cannot be read";
const THREAD_STAT_MISSING: &str = "/proc/thread-self/stat has no majflt field or cannot be read";

/// Read each of the three counters a bounded phase's counts come from
/// once -- the group's `memory.stat` with its two counter files, this
/// thread's `/proc/thread-self/io` and `/proc/thread-self/stat` -- and
/// refuse, naming the file, where one cannot be read: a bounded run or
/// pairing calls it before its floors, and `Counting::new` again for
/// every pass.
pub fn probe_counts(bound: &Bound) -> Result<(), String> {
    bound
        .stat()
        .map_err(|e| format!("the bound's counters: {e}"))?;
    thread_read_bytes().ok_or_else(|| THREAD_IO_MISSING.to_string())?;
    majflt_self().ok_or_else(|| THREAD_STAT_MISSING.to_string())?;
    Ok(())
}

/// The device's sectors read and written so far, from its `stat` file
/// (fields 3 and 7): what a pass's window of them says the device did,
/// whoever asked.
fn dev_sectors(path: &Path) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(path).ok()?;
    let f: Vec<u64> = text
        .split_whitespace()
        .filter_map(|x| x.parse().ok())
        .collect();
    Some((*f.get(2)?, *f.get(6)?))
}

/// The process's bytes read from and written to the device so far, from
/// `/proc/self/io` (`read_bytes`, `write_bytes`), every thread's together.
fn proc_io() -> Option<(u64, u64)> {
    let s = std::fs::read_to_string("/proc/self/io").ok()?;
    let field = |k: &str| -> Option<u64> {
        s.lines()
            .find_map(|l| l.strip_prefix(k))
            .and_then(|v| v.trim().parse().ok())
    };
    Some((field("read_bytes:")?, field("write_bytes:")?))
}

/// A device's `stat`'s (read I/Os, read ticks in ms): the first and
/// fourth fields (`Documentation/block/stat.rst`).
fn dev_read_stat(path: &Path) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut f = text.split_whitespace().map(|x| x.parse::<u64>().ok());
    let ios = f.next()??;
    let ticks = f.nth(2)??;
    Some((ios, ticks))
}

/// A thread's own device reads in bytes and major faults, or none where the
/// kernel does not say.
type OwnCounts = Option<(u64, u64)>;

/// This thread's (`OwnCounts`).
fn own_counts() -> OwnCounts {
    let counts = (thread_read_bytes()?, majflt_self()?);
    #[cfg(test)]
    let counts = OWN_COUNTS.with(|c| (counts.0 + c.get().0, counts.1 + c.get().1));
    Some(counts)
}

#[cfg(test)]
thread_local! {
    /// What a test's engine says a thread read of the device beyond what the
    /// kernel counted, in bytes and faults.
    static OWN_COUNTS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// `own_counts` since `begun`, on the thread that took it.
fn counts_since(begun: OwnCounts) -> OwnCounts {
    let (read, faults) = begun?;
    let (r, f) = own_counts()?;
    Some((r.saturating_sub(read), f.saturating_sub(faults)))
}

/// This thread's own bytes read from the device so far, from
/// `/proc/thread-self/io`; `None` where the file or the field is
/// missing, never a zero that reads as a count.
fn thread_read_bytes() -> Option<u64> {
    read_bytes_of("/proc/thread-self/io")
}

/// The same of every thread of the process, from `/proc/self/io`.
pub(crate) fn process_read_bytes() -> Option<u64> {
    read_bytes_of("/proc/self/io")
}

fn read_bytes_of(file: &str) -> Option<u64> {
    std::fs::read_to_string(file).ok().and_then(|s| {
        s.lines()
            .find_map(|l| l.strip_prefix("read_bytes:"))
            .and_then(|v| v.trim().parse().ok())
    })
}

/// This thread's major page faults so far: the tenth field after the
/// comm's closing parenthesis, two past the minor faults; `None` where
/// the file or the field is missing.
fn majflt_self() -> Option<u64> {
    std::fs::read_to_string("/proc/thread-self/stat")
        .ok()
        .and_then(|s| stat_majflt(&s))
}

fn stat_majflt(stat: &str) -> Option<u64> {
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(9).and_then(|v| v.parse().ok()))
}

/// Where a pass asks whether the second form is what the arm says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ZStage {
    /// After the ordered load, whose `sync` makes the form files.
    Loaded,
    /// After the point reads.
    Read,
    /// After the shuffled load into the pass's second store, whose `sync`
    /// makes that store's form files as the first's made the first's: the
    /// partitions a shuffled load leaves are the ones merges wrote, and a
    /// settle that ran out of rounds before the merges did leaves some raw.
    Shuffled,
}

impl ZStage {
    /// The moment, as the refusal words it.
    fn when(self) -> &'static str {
        match self {
            ZStage::Loaded => "after the load",
            ZStage::Read => "after the reads",
            ZStage::Shuffled => "after the shuffled load",
        }
    }
}

/// The share of a pass's point reads, in percent, that a forced arm may
/// have served from the raw form before the pass is not a measurement of the
/// form: the stop the arm's pre-registration names, `zpage_rawserves` over a
/// hundredth of the reads. The allowance is for what the engine decides on
/// purpose and counts -- a sliver of a partition under the floor, which is
/// read raw by design -- and not for a form file that went out of service,
/// which is refused whatever its share.
const Z_RAW_SHARE_MAX_PCT: u64 = 1;

/// The refusal of an arm whose second form is not what its name says.
/// A forced arm with no form file, or with the partitions it could cover
/// raw, or with a form file out of service, or whose reads went to the raw
/// form beyond the share that is the engine's own decision, posts the raw
/// form's throughput under the form's name; an arm that does not force the
/// form and has read from a form file has been priced as something else.
/// Either is a measurement of the wrong store, found after the load that
/// made it. A partition left raw because it is under the engine's floor is
/// the engine's own decision, counted and printed
/// (`zpage_declined_small_bytes`), and covers nothing the form is for;
/// every other partition without a form file was declined for what it holds
/// or failed, and refuses the pass. A forced stride arm (`ZState::stride`)
/// is held to those rules and, after the ordered load, to at least one
/// stride file.
/// `None` is an engine with no such form, which nothing is asked of.
pub(crate) fn zpages_refusal(
    arm: &str,
    size: u64,
    stage: ZStage,
    z: Option<ZState>,
) -> Result<(), String> {
    let Some(z) = z else { return Ok(()) };
    let wrong = |what: String| {
        Err(format!(
            "{arm} at {size}: {what}, so this is not a measurement of the form"
        ))
    };
    let when = stage.when();
    // The controller's arm promises nothing of the form at any stage: what
    // it builds and reads through is its decision, which the rows carry.
    // A form file out of service is a broken store under any option.
    if z.auto {
        return if z.damaged != 0 {
            wrong(format!(
                "the form is the controller's and {} of {} form files are out of service {when}",
                z.damaged, z.form_files
            ))
        } else {
            Ok(())
        };
    }
    match (stage, z.forced) {
        (ZStage::Loaded | ZStage::Shuffled, true) if z.form_files == 0 => wrong(format!(
            "the form is forced and none of {} partitions has a form file {when} \
             ({} are under the floor; raise the key count)",
            z.partitions, z.small
        )),
        (ZStage::Loaded | ZStage::Shuffled, true) if z.form_files + z.small != z.partitions => {
            wrong(format!(
                "the form is forced and {} of {} partitions have a form file {when} \
                 ({} are under the floor); the rest were declined or failed",
                z.form_files, z.partitions, z.small
            ))
        }
        (ZStage::Loaded | ZStage::Shuffled, true) if z.files != z.form_files || z.stray != 0 => {
            wrong(format!(
                "the form is forced and the store's directory holds {} form files and {} \
                 other files named for the form beside {} live form files {when}: a file no \
                 partition claims is disk the row counts",
                z.files, z.stray, z.form_files
            ))
        }
        (_, true) if z.damaged > 0 => wrong(format!(
            "the form is forced and {} of {} form files are out of service {when}: a check \
             of one of their pages failed, and a partition is read raw from then on",
            z.damaged, z.form_files
        )),
        // The stride form is asked of every build and falls to the block
        // form in the same call where a partition does not qualify, so the
        // coverage rules above hold a stride arm as they hold the block
        // arm, a declined partition being a block file; what they cannot
        // see is a store where every partition declined, whose reads are
        // the block form's under the stride form's name. Asked at the
        // ordered load, whose keys and values are the shape the form is
        // for; the shuffled store's partitions are merge outputs, and what
        // qualifies there is the counts' to say, not this refusal's. Asked
        // of an arm that forces the form alone: the engine ships the stride
        // form under its controller, so an arm with the compact form off
        // carries the option too, and builds no form file of either kind.
        (ZStage::Loaded, true) if z.stride && z.stride_files == 0 => wrong(format!(
            "the stride form is forced and none of {} form files is a stride file {when}: \
             every partition declined it (`zpage_stride_no_*` says why), so the reads \
             are the block form's",
            z.form_files
        )),
        (ZStage::Read, true) if z.reads == 0 => wrong(
            "the form is forced and no point read of the pass was answered from a form file".into(),
        ),
        (ZStage::Read, true) if z.raw * 100 > (z.reads + z.raw) * Z_RAW_SHARE_MAX_PCT => {
            wrong(format!(
                "the form is forced and {} of {} reads and counts went to the raw form \
                 (over {Z_RAW_SHARE_MAX_PCT}%)",
                z.raw,
                z.reads + z.raw
            ))
        }
        (ZStage::Read, false) if z.reads != 0 => wrong(format!(
            "the form is not forced and {} point reads were answered from a form file",
            z.reads
        )),
        _ => Ok(()),
    }
}

/// The bytes of the key of index `n`.
fn key_of(km: &KeyMap, n: u64) -> Vec<u8> {
    match km.width() {
        16 => key_of_w::<16>(km, n),
        _ => key_of_w::<{ crate::workload::KEY_MAX }>(km, n),
    }
}

fn key_of_w<const N: usize>(km: &KeyMap, n: u64) -> Vec<u8> {
    let mut kb = [0u8; N];
    km.key_into(n, &mut kb);
    kb.to_vec()
}

/// Refuses a pass whose answers are not the store's: `got` bytes handed back
/// where the store holds `want`, taken once the clock has stopped. An engine
/// that ends its scans early or misses a key posts a higher rate for it.
pub(crate) fn answered(
    arm: &str,
    size: u64,
    pass: &str,
    got: u64,
    want: u64,
) -> Result<(), String> {
    if got == want {
        return Ok(());
    }
    Err(format!(
        "{arm} at {size}: {pass} read back {got} bytes and the store holds {want}; \
         a pass over a different store is not a measurement"
    ))
}

/// The single-threaded point reads of a pass, for their rate: `reads` of
/// them and on to the minimum (`stretch`), each over a key drawn uniformly
/// from the loaded set, with no clock read between them, the phase counted
/// around, and the reads made and their seconds returned. How long a read
/// takes is a pass of its own (`read_latency_w`). Then the question whether
/// a forced arm read through its form, asked here and not left to the row:
/// reads that went to the raw form post its throughput under the form's
/// name.
///
/// In a duet each side makes as many more first, and `READ_LEAD` at least, in
/// no count and no rate. The two stores share one cache, and the side whose
/// load ended last has pushed the other's out of it. The sides do not meet
/// again after them: the one that came last to that meeting would have been
/// alone with the cache.
#[allow(clippy::too_many_arguments)]
fn read_phase_w<const N: usize>(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    km: &KeyMap,
    reads: u64,
    min: f64,
    value_size: usize,
    counting: &mut Counting<'_>,
) -> Result<(u64, f64), String> {
    let mut kb = [0u8; N];
    let mut g = KeyGen::new(KeyDist::Uniform, size, READ_SEED);
    let mut bytes = 0u64;
    phase_mark(arm, "read", "start");
    if crate::duet::on() {
        let mut g = KeyGen::new(KeyDist::Uniform, size, READ_LEAD_SEED);
        let mut bytes = 0u64;
        let lead = reads.max(READ_LEAD);
        for _ in 0..lead {
            km.key_into(g.next(), &mut kb);
            bytes += e.get(&kb)? as u64;
        }
        answered(arm, size, "read's lead", bytes, lead * value_size as u64)?;
    }
    let c0 = counting.begin();
    let t = now();
    let reads = stretch(t, reads, min, |_, n| {
        for _ in 0..n {
            km.key_into(g.next(), &mut kb);
            bytes += e.get(&kb)? as u64;
        }
        Ok(())
    })?;
    let read_s = t.elapsed().as_secs_f64();
    phase_mark(arm, "read", "end");
    counting.end(c0, "read", ONE_THREAD, None, reads, read_s);
    answered(arm, size, "read", bytes, reads * value_size as u64)?;
    zpages_refusal(arm, size, ZStage::Read, e.zpages_state())?;
    Ok((reads, read_s))
}

/// `read_phase_w` at the keys' width, chosen once.
#[allow(clippy::too_many_arguments)]
fn read_phase(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    km: &KeyMap,
    reads: u64,
    min: f64,
    value_size: usize,
    counting: &mut Counting<'_>,
) -> Result<(u64, f64), String> {
    by_width!(
        km.width(),
        read_phase_w::<N>(e, arm, size, km, reads, min, value_size, counting)
    )
}

/// How long a point read takes, over the store the rate's pass read: the
/// rate's reads again, `LATENCY_READS` of them at most and on to the
/// minimum, over keys of its own draw and with the clock read on either
/// side of each. Its p99 in microseconds, the clock's own cost in it.
#[allow(clippy::too_many_arguments)]
fn read_latency_w<const N: usize>(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    km: &KeyMap,
    reads: u64,
    min: f64,
    value_size: usize,
    counting: &mut Counting<'_>,
) -> Result<f64, String> {
    let mut kb = [0u8; N];
    let mut g = KeyGen::new(KeyDist::Uniform, size, READ_LATENCY_SEED);
    let mut h = Hist::new();
    let mut bytes = 0u64;
    let c0 = counting.begin();
    let tail = std::env::var_os("SUPDB_READ_TAIL").is_some();
    let u0 = if tail { thread_usage() } else { [0; 4] };
    phase_mark(arm, READ_LATENCY, "start");
    let t = now();
    let reads = stretch(t, reads.min(LATENCY_READS), min, |_, n| {
        for _ in 0..n {
            km.key_into(g.next(), &mut kb);
            let t1 = now();
            bytes += e.get(&kb)? as u64;
            h.record(t1.elapsed().as_nanos() as u64);
        }
        Ok(())
    })?;
    let read_s = t.elapsed().as_secs_f64();
    phase_mark(arm, READ_LATENCY, "end");
    counting.end(c0, READ_LATENCY, "", None, reads, read_s);
    answered(arm, size, READ_LATENCY, bytes, reads * value_size as u64)?;
    // The pass's reads by percentile, where the row carries the ninety-ninth
    // alone, and the reading thread's faults of each kind beside them: the
    // percentile the faults begin at is one minus their share of the reads.
    if tail {
        let u = thread_usage();
        let us = |p: f64| h.percentile(p) as f64 / 1000.0;
        eprintln!(
            "readtail {arm} size {size} reads {reads} p50_us {:.2} p90_us {:.2} p99_us {:.2} p999_us {:.2} p9999_us {:.2} max_us {:.2} minflt {} majflt {}",
            us(50.0),
            us(90.0),
            us(99.0),
            us(99.9),
            us(99.99),
            us(100.0),
            u[2] - u0[2],
            u[3] - u0[3]
        );
    }
    Ok(h.percentile(99.0) as f64 / 1e3)
}

/// `read_latency_w` at the keys' width, chosen once.
#[allow(clippy::too_many_arguments)]
fn read_latency(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    km: &KeyMap,
    reads: u64,
    min: f64,
    value_size: usize,
    counting: &mut Counting<'_>,
) -> Result<f64, String> {
    by_width!(
        km.width(),
        read_latency_w::<N>(e, arm, size, km, reads, min, value_size, counting)
    )
}

/// What a load returns (`load`): its seconds, the bytes the process dirtied
/// and its commits.
type Load = (f64, u64, Hist);

/// The audit's name for how long the wait for what a shuffled load left
/// running took, microseconds.
const SETTLE_US: &str = "settle_us";

/// What `device_bytes` makes and reads beside it.
struct Loading<T> {
    got: T,
    /// The engine's own work still running where `got`'s clock stopped
    /// (`Engine::background`), and where the wait for it was made, how long
    /// that took (`SETTLE_US`): what the clock left out.
    left: Vec<(String, u64)>,
    /// None where the store is on no device the kernel counts.
    device: Option<LoadBytes>,
    /// The part of the device's bytes only the sync after the arm's own
    /// found to write.
    after_sync: Option<u64>,
}

/// What `run` writes, its last write the arm's `sync`, and what the store's
/// device wrote for it (`bench/DESIGN.md`): the filesystem synced before the
/// first batch, so that the window holds nothing an earlier pass left the
/// kernel to write, and again after the arm's `sync`, so that it holds
/// everything `run` handed the kernel -- what an engine leaves to writeback
/// (supdb's ordered indexes, unsynced by design), the journal and the
/// metadata. `owed` waits first for the merges a `sync` leaves in flight
/// (`Engine::settle`): writes in no order owe them, and the pass after them
/// begins by settling the store. All of it is outside the clock, which `run`
/// keeps.
fn device_bytes<T>(
    e: &mut dyn Engine,
    (dir, store_dev): (&Path, Option<&env::DeviceWrites>),
    owed: bool,
    run: impl FnOnce(&mut dyn Engine) -> Result<T, String>,
) -> Result<Loading<T>, String> {
    let dev = || store_dev.and_then(env::DeviceWrites::written_bytes);
    env::sync_filesystem(dir)?;
    let d0 = dev();
    let h0 = env::IoCounters::read_now();
    let got = run(e)?;
    // Before anything that waits: the settle under it ends what it asks of,
    // and a sync of the filesystem gives a merge the time to end in.
    let mut left = owned(e.background());
    let d1 = dev();
    if owed {
        let t = now();
        e.settle()?;
        left.push((SETTLE_US.into(), t.elapsed().as_micros() as u64));
    }
    env::sync_filesystem(dir)?;
    let h2 = env::IoCounters::read_now().since(&h0);
    let d2 = dev();
    // What the device wrote, and of it what the process handed the kernel
    // in the same window (`LoadBytes`).
    let device = d0
        .zip(d2)
        .map(|(a, c)| LoadBytes::of(c.saturating_sub(a), h2.handed_bytes, &e.features()));
    let after_sync = d2.zip(d1).map(|(c, b)| c.saturating_sub(b));
    Ok(Loading {
        got,
        left,
        device,
        after_sync,
    })
}

/// One load `run` makes, what it left running and what the store's device
/// wrote for it (`device_bytes`).
fn device_window(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    counting: &Counting<'_>,
    owed: bool,
    run: impl FnOnce(&mut dyn Engine) -> Result<Load, String>,
) -> Result<Loaded, String> {
    let on = (&*counting.store_dir, counting.store_dev.as_ref());
    let Loading {
        got: (secs, dirtied, commits),
        left,
        device,
        after_sync,
    } = device_bytes(e, on, owed, run)?;
    // Beside the load's phases: the process's count of what it dirtied
    // (`/proc/self/io`) next to the device's, and the part of the device's
    // that only the sync after the arm's own found to write.
    if std::env::var_os("SUPDB_LOAD_PHASES").is_some() {
        let mb = |b: Option<u64>| b.map_or("n/a".to_string(), |b| format!("{:.4}", b as f64 / 1e6));
        eprintln!(
            "loadbytes {arm} size {size} device_mb {} handed_mb {} process_mb {} after_sync_mb {} \
             device {} handed {}",
            mb(device.map(|b| b.device)),
            mb(device.and_then(|b| b.handed)),
            mb(Some(dirtied)),
            mb(after_sync),
            device.map_or(-1, |b| b.device as i64),
            device.and_then(|b| b.handed).map_or(-1, |h| h as i64)
        );
    }
    Ok(Loaded {
        loads: 1,
        secs,
        device,
        commits,
        stall_us: None,
        left,
    })
}

/// The pass's store loaded in key order, its seconds and the bytes its
/// device wrote returned (`device_window`). Then the question whether a forced arm's form covers it:
/// the form files are made by the `sync` the load ends in, so a forced arm
/// that is not covered, or a stride arm with no stride file, is refused here
/// and not after the hour its reads would take.
fn ordered_load(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    plan: &Plan,
    payload: &Payload,
    counting: &Counting<'_>,
) -> Result<Loaded, String> {
    let loaded = device_window(e, arm, size, counting, false, |e| {
        e.ordered_load(true)?;
        let got = counting.spent(|| load(e, size, plan, payload, Batch::flush, |i| i))?;
        e.ordered_load(false)?;
        Ok(got)
    })?;
    zpages_refusal(arm, size, ZStage::Loaded, e.zpages_state())?;
    Ok(loaded)
}

/// What a store's build measured (`repeat_until_min`), summed over the
/// builds made to last the minimum.
trait Built {
    /// The builds' seconds together.
    fn secs(&self) -> f64;
    /// This build's sums and `later`'s together, with the later store's
    /// own quantities: the store the builds leave is the last one's.
    fn then(self, later: Self) -> Self;
}

/// A store loaded, once or several times to last the minimum
/// (`repeat_until_min`): the loads made and their seconds together, every
/// load's commits, and the last store's device bytes and stalls, since
/// the store a pass reads after is the last one loaded.
#[derive(Debug)]
struct Loaded {
    loads: u64,
    secs: f64,
    device: Option<LoadBytes>,
    commits: Hist,
    stall_us: Option<u64>,
    /// What a load left running where its clock stopped (`Loading::left`),
    /// the most of each over the loads: the seconds are every load's.
    left: Vec<(String, u64)>,
}

impl Built for Loaded {
    fn secs(&self) -> f64 {
        self.secs
    }

    fn then(self, later: Loaded) -> Loaded {
        let mut commits = self.commits;
        commits.merge(&later.commits);
        let mut left = self.left;
        for (name, x) in &later.left {
            match left.iter_mut().find(|(n, _)| n == name) {
                Some((_, most)) => *most = (*most).max(*x),
                None => left.push((name.clone(), *x)),
            }
        }
        Loaded {
            loads: self.loads + later.loads,
            secs: self.secs + later.secs,
            commits,
            left,
            ..later
        }
    }
}

impl Built for (multi::Form, u64, f64) {
    fn secs(&self) -> f64 {
        self.2
    }

    fn then(self, later: Self) -> Self {
        (later.0, self.1 + later.1, self.2 + later.2)
    }
}

/// A store `build` makes in `dir`, fresh into a primed pool
/// (`prime_fresh_pool`), made again while the builds together have lasted
/// less than `min` seconds: the last store, the builds' sums
/// (`Built::then`), and the dearest price a prime read. A timed phase
/// that builds a store -- a load, the appends of keys of several values --
/// cannot go on past its count as the phases on a store do (`stretch`),
/// since its count is the store; a second store of the same keys is the
/// same build again, so the phase's rate is every build's keys over every
/// build's seconds. Each store is dropped and its memory given back before
/// the next is primed, as every pass's stores are. The two sides of a duet
/// build as many (`duet::both`), and meet where each build's clock starts,
/// its store made and open: a side that made its own later would end later.
fn repeat_until_min<B: Built>(
    dir: &Path,
    plan: &Plan,
    size: u64,
    min: f64,
    mut build: impl FnMut(&Path) -> Result<(Box<dyn Engine>, B), String>,
) -> Result<(Box<dyn Engine>, B, f64), String> {
    let mut sum: Option<B> = None;
    let mut prime = f64::NAN;
    loop {
        let p = prime_fresh_pool(prime_bytes_for(size, plan.bound_bytes()))?;
        prime = if prime.is_nan() { p } else { prime.max(p) };
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let (e, got) = build(dir)?;
        let got = match sum.take() {
            Some(before) => before.then(got),
            None => got,
        };
        if min == 0.0 || crate::duet::both(got.secs() >= min) {
            return Ok((e, got, prime));
        }
        sum = Some(got);
        drop(e);
        release_freed_memory();
    }
}

/// The ordered load's bytes at the device and what the process handed the
/// kernel across the same window (`ordered_load`): the second is the
/// engine's and its harness's write calls, file by file as written, and
/// the first is those once the filesystem has done with them -- blocks
/// rewritten in the page cache written once, files removed before
/// writeback not written, and the journal's and the metadata's blocks
/// added, which move with when the journal commits.
/// None where the engine writes its files other than by write calls
/// (`Features::write_calls`), whose bytes the count cannot see, and where
/// the platform keeps no count of them (`IoCounters::handed_bytes`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoadBytes {
    pub device: u64,
    pub handed: Option<u64>,
}

impl LoadBytes {
    /// The device's bytes, and the bytes handed where the platform
    /// counted them and the engine's features say its writes are write
    /// calls.
    pub fn of(device: u64, handed: Option<u64>, f: &Features) -> LoadBytes {
        LoadBytes {
            device,
            handed: handed.filter(|_| f.write_calls),
        }
    }
}

/// The pass's second store loaded in a shuffled order, its seconds and its
/// commits returned. Then the question whether a forced arm's form covers
/// it: the store is the one a shuffled load's merges wrote, and the form's
/// `sync` gives up on a store whose merges outlast its rounds, so the lag
/// sweep that follows would be over the raw form under the form's name.
fn shuffled_load(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    plan: &Plan,
    payload: &Payload,
    counting: &Counting<'_>,
) -> Result<Loaded, String> {
    let perm = Permutation::new(size, 0x5EED);
    let loaded = device_window(e, arm, size, counting, true, |e| {
        counting.spent(|| load(e, size, plan, payload, Batch::flush, |i| perm.at(i)))
    })?;
    zpages_refusal(arm, size, ZStage::Shuffled, e.zpages_state())?;
    Ok(loaded)
}

/// The ordered load made by the call that replaces a key's value
/// (`Engine::update_batch`): what a caller who puts gets, where `load`
/// writes each key as new.
pub const LOAD_PUT_WORKLOAD: &str = "load-put";

/// What the ordered load written as puts measured (`LOAD_PUT_WORKLOAD`).
#[derive(Clone, Debug, Serialize, Deserialize)]
struct LoadPut {
    ops_s: f64,
    commit_p99_us: f64,
    commits: u64,
}

/// The workload of the tails beside the segment work (`beside_rewrite`).
pub const BESIDE_WORKLOAD: &str = "beside-rewrite";

/// The updates a second offered beside the reads (`beside_paced`), each a
/// workload of its own.
pub const BESIDE_RATES: [Offered; 3] = [
    Offered::new(10_000, 0.5, "beside-10k"),
    Offered::new(30_000, 0.5, "beside-30k"),
    // The hundred commits a p99 is drawn over.
    Offered::new(100_000, 1.0, "beside-100k"),
];

/// One rate of `BESIDE_RATES`: updates a second, the seconds they are
/// offered for, and the workload's name.
#[derive(Clone, Copy, Debug)]
pub struct Offered {
    rate: u64,
    secs: f64,
    workload: &'static str,
}

impl Offered {
    const fn new(rate: u64, secs: f64, workload: &'static str) -> Offered {
        Offered {
            rate,
            secs,
            workload,
        }
    }
}

/// The part of an offered rate an arm takes to have held it.
const BESIDE_HELD: f64 = 0.95;

/// Whether a workload is reads beside a writer going as fast as its engine
/// lets it, by its name in a row today or a banked one's.
pub fn is_beside_unpaced(workload: &str) -> bool {
    [BESIDE_WORKLOAD, "beside"].contains(&workload)
}

/// Whether a workload is reads beside updates offered at a rate.
pub fn is_beside_paced(workload: &str) -> bool {
    offered_rate(workload).is_some()
}

/// The updates a second `workload` offers, where it offers a rate.
pub fn offered_rate(workload: &str) -> Option<u64> {
    let of = BESIDE_RATES.iter().find(|o| o.workload == workload);
    of.map(|o| o.rate)
}

/// Whether an arm that made `made` updates a second held the `offered`.
pub fn held_rate(offered: u64, made: f64) -> bool {
    made >= BESIDE_HELD * offered as f64
}

const BESIDE_READ_SEED: u64 = 0xBE51;
const BESIDE_WRITE_SEED: u64 = 0xBE52;
const BESIDE_VALUE_SEED: u64 = 0xBE53;

/// The tails of a read and of a commit while the store rewrites itself:
/// the arm's own handle updates every key once in a random order, or as
/// many of them as the count is divided to (`Plan::divided`, a thousand
/// commits at least), in batches of the plan's size with each commit timed,
/// and starts the order again where that is under the minimum pass; while
/// one thread of its own reads keys drawn uniformly over the store and times
/// each read, from its open to the last commit, one read at the least. What
/// runs beside them is whatever the writes set off: supdb's seals and
/// merges, RocksDB's flushes and compactions, LMDB's page reuse. The reader
/// asks for the last commit before each read that follows one
/// (`ThreadReader::fresh`), inside that read's time, so a read sees what a
/// read through the arm's own handle would. Every key was loaded with a
/// value of the plan's size and every update writes one, so a read that
/// hands back anything else is an error, not a sample.
///
/// An operation of the phase's counts is a read or an update, and what the
/// two threads read of the device is the operating threads' own: a rewrite
/// is made of both, and the reads made beside it are as many as its length
/// leaves time for.
fn beside_rewrite(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    plan: &Plan,
    payload: &Payload,
    counting: &mut Counting<'_>,
) -> Result<Beside, String> {
    by_width!(
        plan.keys.key_len(),
        beside_rewrite_w::<N>(e, arm, size, plan, payload, counting, None)
    )
}

/// `beside_rewrite` with the bytes the device wrote a byte updated, to the end
/// of a `sync` and the merges it leaves: a buffered commit's bytes are in no
/// device before the one, nor all of a store's rewriting before the other.
fn beside_rewrite_priced(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    plan: &Plan,
    payload: &Payload,
    counting: &mut Counting<'_>,
) -> Result<Beside, String> {
    let at = counting.store_dir.clone();
    let dev = env::DeviceWrites::of(&at);
    e.sync()?;
    e.settle()?;
    let Loading {
        mut got, device, ..
    } = device_bytes(e, (&at, dev.as_ref()), true, |e| {
        let got = beside_rewrite_counted(e, arm, size, plan, payload, counting)?;
        e.sync()?;
        Ok(got)
    })?;
    let of = got.updates as f64 * (plan.keys.key_len() + plan.value_size) as f64;
    got.device_bpb = device.map(|w| w.device as f64 / of);
    Ok(got)
}

/// `beside_rewrite` with the store's counters around the pass under
/// `SUPDB_LAG_COUNTERS`, as around a lag point.
fn beside_rewrite_counted(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    plan: &Plan,
    payload: &Payload,
    counting: &mut Counting<'_>,
) -> Result<Beside, String> {
    let watched = std::env::var_os("SUPDB_LAG_COUNTERS").is_some().then(|| {
        (
            e.counters(),
            lag_majflt(),
            minflt_of("supdb-upkeep"),
            minflt_self(),
        )
    });
    let got = beside_rewrite(e, arm, size, plan, payload, counting)?;
    if let Some((k0, mf0, up0, main0)) = watched {
        let mf1 = lag_majflt();
        let k1 = e.counters();
        counters_line(
            "lagcounters",
            arm,
            BESIDE_WORKLOAD,
            (
                minflt_of("supdb-upkeep").saturating_sub(up0),
                minflt_self().saturating_sub(main0),
            ),
            (got.secs * 1e3, got.secs * 1e3),
            &k0,
            &k1,
        );
        census_line("lagcensus", arm, BESIDE_WORKLOAD, e, true);
        let of =
            |c: &[(&str, f64)], n: &str| c.iter().find(|(k, _)| *k == n).map_or(0.0, |(_, v)| *v);
        let d = |n: &str| of(&k1, n) - of(&k0, n);
        eprintln!(
            "besideforms {arm} abandons {:.0} unscanned {:.0} trims {:.0} settle_off {:.0} settle_far {:.0} \
             settle_noroom {:.0} settle_notdue {:.0} | majflt up {} maint {} main {}",
            d("upkeep_abandons"),
            d("upkeep_abandons_unscanned"),
            d("forms_trims"),
            d("settle_off"),
            d("settle_far"),
            d("settle_noroom"),
            d("settle_notdue"),
            mf1[0].saturating_sub(mf0[0]),
            mf1[1].saturating_sub(mf0[1]),
            mf1[2].saturating_sub(mf0[2]),
        );
    }
    Ok(got)
}

/// `beside_rewrite` with the updates offered at a rate (`Offered`), so that
/// every arm's reads are beside the same writes: batch `i` is due `i` batches' time from the start, the writer
/// waits for it, and its commit is timed from when it was due, so a stall
/// is in the time of every commit it kept waiting. The store owes no
/// merges at the start (`Engine::settle`), and is read through after they
/// have ended (`rewarm`): an engine with a cache of its own finds none of a
/// new file's blocks in it.
#[allow(clippy::too_many_arguments)]
fn beside_paced(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    plan: &Plan,
    payload: &Payload,
    counting: &mut Counting<'_>,
    offered: Offered,
    rewarms: &mut u32,
) -> Result<BesidePaced, String> {
    e.settle()?;
    *rewarms += rewarm(e, arm, size, &plan.keymap(size), plan)?;
    let got = by_width!(
        plan.keys.key_len(),
        beside_rewrite_w::<N>(e, arm, size, plan, payload, counting, Some(offered))
    )?;
    Ok(BesidePaced {
        offered: offered.rate,
        got,
    })
}

/// What a rewrite of `made` updates beside a reader wrote, drawn again
/// (`beside_rewrite_w`).
fn beside_writes(size: u64, made: u64, wrote: &mut Wrote) {
    let (order, draws) = (Permutation::new(size, BESIDE_WRITE_SEED), wrote.draws());
    let mut vrng = Rng::new(BESIDE_VALUE_SEED);
    for i in 0..made {
        wrote.put((order.at(i % size), draws.next(&mut vrng)));
    }
}

/// `beside_rewrite` at the keys' width, chosen once (`by_width`), its
/// updates offered at a rate where one is named (`beside_paced`).
#[allow(clippy::too_many_arguments)]
fn beside_rewrite_w<const N: usize>(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    plan: &Plan,
    payload: &Payload,
    counting: &mut Counting<'_>,
    offered: Option<Offered>,
) -> Result<Beside, String> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    let workload = offered.map_or(BESIDE_WORKLOAD, |o| o.workload);
    let km = plan.keymap(size);
    let opener = e.thread_reader()?;
    let stop = Arc::new(AtomicBool::new(false));
    let commits = Arc::new(AtomicU64::new(0));
    let want = plan.value_size;
    let reader = {
        let (stop, commits, km) = (stop.clone(), commits.clone(), km.clone());
        std::thread::Builder::new()
            .name("beside-reader".into())
            .spawn(move || -> Result<(Hist, u64, f64, OwnCounts), String> {
                let mut r = opener()?;
                let mut g = KeyGen::new(KeyDist::Uniform, size, BESIDE_READ_SEED);
                let mut kb = [0u8; N];
                let mut h = Hist::new();
                let (mut seen, mut n) = (0u64, 0u64);
                let own0 = own_counts();
                let t = Instant::now();
                // A read before the first look at the stop, so a rewrite
                // shorter than the reader's open still has one.
                loop {
                    km.key_into(g.next(), &mut kb);
                    let t0 = Instant::now();
                    let c = commits.load(Ordering::Acquire);
                    if c != seen {
                        r.fresh()?;
                        seen = c;
                    }
                    let got = r.get(&kb)?;
                    h.record(t0.elapsed().as_nanos() as u64);
                    if got != want {
                        return Err(format!(
                            "a read beside the rewrite handed back {got} bytes of a key \
                             loaded with {want}"
                        ));
                    }
                    n += 1;
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                }
                let secs = t.elapsed().as_secs_f64();
                Ok((h, n, secs, counts_since(own0)))
            })
            .map_err(|e| e.to_string())?
    };
    let updates = plan
        .divided(size)
        .max((BESIDE_COMMITS * plan.batch as u64).min(size));
    let order = Permutation::new(size, BESIDE_WRITE_SEED);
    let mut vrng = Rng::new(BESIDE_VALUE_SEED);
    let mut buf = Batch::with_capacity(plan.batch, payload.value_size());
    let mut kb = [0u8; N];
    let mut ch = Hist::new();
    let rewrites0 = e.rewrites();
    let c0 = counting.begin();
    let own0 = own_counts();
    phase_mark(arm, workload, "start");
    let t = Instant::now();
    // The rewrite's count and on to the minimum (`stretch`): every update
    // is of a key loaded, so the store's keys are the count's whatever the
    // arm's rate, and the reader's window is the rewrite's.
    let wrote = (|| -> Result<u64, String> {
        let mut commit = |buf: &mut Batch, e: &mut dyn Engine, t0: Instant| -> Result<(), String> {
            buf.flush_updates(e)?;
            ch.record(t0.elapsed().as_nanos() as u64);
            commits.fetch_add(1, Ordering::Release);
            Ok(())
        };
        if let Some(Offered { rate, secs, .. }) = offered {
            let wait =
                |due: Instant| std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let each = plan.batch as f64 / rate as f64;
            let batches = (secs / each).ceil() as u64;
            let due = |b: u64| t + std::time::Duration::from_secs_f64(b as f64 * each);
            for b in 0..batches {
                for i in b * plan.batch as u64..(b + 1) * plan.batch as u64 {
                    km.key_into(order.at(i % size), &mut kb);
                    buf.push(&kb, payload.get(&mut vrng));
                }
                wait(due(b));
                commit(&mut buf, &mut *e, due(b))?;
            }
            // The last batch's time is in the window, so the rate made is
            // the one offered and no more.
            wait(due(batches));
            return Ok(batches * plan.batch as u64);
        }
        let made = stretch(t, updates, plan.min_pass_secs, |from, more| {
            for i in from..from + more {
                km.key_into(order.at(i % size), &mut kb);
                buf.push(&kb, payload.get(&mut vrng));
                if buf.len() == plan.batch {
                    commit(&mut buf, &mut *e, Instant::now())?;
                }
            }
            Ok(())
        })?;
        if !buf.is_empty() {
            commit(&mut buf, &mut *e, Instant::now())?;
        }
        Ok(made)
    })();
    let secs = t.elapsed().as_secs_f64();
    stop.store(true, Ordering::Release);
    phase_mark(arm, workload, "end");
    let wrote_own = counts_since(own0);
    let read = reader
        .join()
        .map_err(|_| format!("{arm} at {size}: the reader beside the rewrite panicked"))?;
    let updates = wrote?;
    let (h, reads, read_secs, read_own) = read.map_err(|e| format!("{arm} at {size}: {e}"))?;
    let own = wrote_own.zip(read_own).map(|(w, r)| (w.0 + r.0, w.1 + r.1));
    // Uncounted where a thread's counters could not be read, as `begin` is.
    let c0 = c0.filter(|_| own.is_some());
    counting.end(c0, workload, "", own, reads + updates, secs);
    let rewrites = rewrites0
        .zip(e.rewrites())
        .map(|(a, b)| b.saturating_sub(a));
    let us = |h: &Hist, p: f64| h.percentile(p) as f64 / 1e3;
    Ok(Beside {
        rewrites,
        reads,
        commits: ch.len(),
        updates,
        device_bpb: None,
        reads_s: reads as f64 / read_secs,
        read_p50_us: us(&h, 50.0),
        read_p99_us: us(&h, 99.0),
        read_p999_us: us(&h, 99.9),
        commit_p99_us: us(&ch, 99.0),
        commit_p999_us: us(&ch, 99.9),
        updates_s: updates as f64 / secs,
        secs,
        own,
    })
}

/// How a pass in a process of its own ended: with its result, or killed
/// by SIGKILL, which under a bound is the group's limit. A kill is a cell
/// of the row and not the end of the run: the kill names the arm, the
/// rung, the rep and the phase after the last the pass recorded
/// (`PhaseTrace`), and the run goes on to the next arm, so the hours the
/// other arms took stand. The command exits with the kill's status, 137,
/// once the row is written (`main`), which is the status a bounded run's
/// wrapper reads.
pub enum PassOutcome {
    /// Boxed: a pass's result is three times a kill's size, and the
    /// threaded mixes' rates took it past what the two are passed around
    /// as one type at.
    Done(Box<OnePass>),
    Killed(Kill),
}

/// What a pass's own process is handed (`pass_in_child` writes it,
/// `one_pass_child` reads it): the arm, its store's directory, the rung
/// and the rep, LMDB's map size, the plan whole, and where the result
/// goes.
#[derive(Serialize)]
struct PassSpecRef<'a> {
    arm: &'a str,
    dir: &'a Path,
    size: u64,
    rep: usize,
    map_gb: usize,
    plan: &'a Plan,
    out: &'a Path,
}

#[derive(Deserialize)]
struct PassSpec {
    arm: String,
    dir: PathBuf,
    size: u64,
    #[serde(default)]
    rep: usize,
    map_gb: usize,
    plan: Plan,
    out: PathBuf,
}

/// The workload a bounded row records each pass's start under: what the
/// pass's group held (`group_bytes`) and the pass's own resident bytes
/// (`process_bytes`) before the pass did anything. A record and not a
/// measurement: the gate judges none of it (`gate::is_audit`) and the
/// figures draw none of it; the run checks it (`audit_note`).
pub const AUDIT_WORKLOAD: &str = "bound-start";

/// The quantity a bounded row's audit holds the allocator's heaps under
/// (`OnePass::malloc_heaps`).
pub const MALLOC_HEAPS: &str = "malloc_heaps";

/// The most a pass's group may hold at its start before the run says so:
/// a pass in a group of its own starts at its own process's first pages, a
/// few megabytes, and a group shared with the run's process (`Mode::Shared`)
/// at the run's too, which is the case this exists to name.
pub const AUDIT_START_BYTES: u64 = 32 << 20;

/// The line a pass whose group held more than `AUDIT_START_BYTES` at its
/// start is reported with, or none.
pub fn audit_note(arm: &str, size: u64, rep: usize, one: &OnePass) -> Option<String> {
    let b = one.bound_start_bytes?;
    (b > AUDIT_START_BYTES).then(|| {
        format!(
            "AUDIT: the pass of {arm} at {size} keys, rep {rep}, began with {} MB charged to its              bound, over the {} MB a pass in a group of its own begins with",
            b >> 20,
            AUDIT_START_BYTES >> 20
        )
    })
}

/// The line a pass that began with less room above its group than its
/// bound is reported with, or none: `limit` is the bound, and the room is
/// `room` what the groups above the pass's had left
/// (`OnePass::bound_room_above`).
/// Such a pass can be made to give pages up before it reaches its own
/// limit, by a limit nobody set for it.
pub fn room_note(
    arm: &str,
    size: u64,
    rep: usize,
    room: Option<u64>,
    limit: Option<u64>,
) -> Option<String> {
    let (room, limit) = (room?, limit?);
    (room < limit).then(|| {
        format!(
            "AUDIT: the pass of {arm} at {size} keys, rep {rep}, began with {} MB of room in the \
             groups above its own for a bound of {} MB: a group above was that near its limit, \
             and takes pages from the pass as it fills (free that group's page cache first: as \
             root, sync; echo 1 > /proc/sys/vm/drop_caches)",
            room >> 20,
            limit >> 20
        )
    })
}

/// The seam a test holds memory in a run's own process with:
/// `SUPDB_BENCH_PARENT_BALLAST=<bytes>`, touched and held until the value
/// returned is dropped. A pass's bound must see none of it.
pub const PARENT_BALLAST: &str = "SUPDB_BENCH_PARENT_BALLAST";

/// The ballast `PARENT_BALLAST` asks for, every page written so that it is
/// resident, or none.
pub fn parent_ballast() -> Option<Vec<u8>> {
    let bytes: usize = std::env::var(PARENT_BALLAST).ok()?.parse().ok()?;
    let mut v = vec![0u8; bytes];
    for i in (0..v.len()).step_by(4096) {
        v[i] = 1;
    }
    Some(std::hint::black_box(v))
}

/// The number of the next pass group a bounded run makes (`Bound::pass`),
/// one a pass, so that no two passes of a run share a group's name.
static PASS_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// `one_pass` in a process of its own (`Plan::fresh_process`): this
/// binary again, `bench one-pass SPEC`, which under a bound joins a group
/// of its own before it runs anything (`Bound::pass`), with the
/// pass's spec in a file beside the store and its result written to
/// another, since the pass prints its own lines to both streams and the
/// result must not share one. A child killed by SIGKILL is the bound's
/// kill, answered as the outcome it is (`PassOutcome::Killed`) with the
/// phase the child had last recorded.
fn pass_in_child(
    arm: &str,
    dir: &Path,
    size: u64,
    rep: usize,
    map_gb: usize,
    plan: &Plan,
) -> Result<PassOutcome, String> {
    let spec_path = PathBuf::from(format!("{}.spec.json", dir.display()));
    let out = PathBuf::from(format!("{}.pass.json", dir.display()));
    // Under a bound, the pass's own group (`Bound::pass`), made here with
    // the limit on it and removed when the pass is done; the pass's process
    // joins it before it runs anything and is handed it in its spec, so its
    // counts and its start are its own group's.
    let group = match &plan.bound {
        Some(b) => Some(
            b.pass(PASS_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                .map_err(|e| format!("the pass's group: {e}"))?,
        ),
        None => None,
    };
    let child_plan;
    let plan = match &group {
        Some(g) => {
            let mut p = plan.clone();
            p.bound = Some(g.bound());
            child_plan = p;
            &child_plan
        }
        None => plan,
    };
    let spec = PassSpecRef {
        arm,
        dir,
        size,
        rep,
        map_gb,
        plan,
        out: &out,
    };
    let text = serde_json::to_vec(&spec).map_err(|e| format!("the pass's spec: {e}"))?;
    std::fs::write(&spec_path, text).map_err(|e| format!("writing the pass's spec: {e}"))?;
    let exe = std::env::current_exe().map_err(|e| format!("this binary's own path: {e}"))?;
    // PROBE: `SUPDB_PASS_WRAP` names a command the pass's process is
    // started under, its words split at spaces (a heap profiler's, say),
    // inside the pass's group; never set for a row.
    let wrap: Vec<String> = std::env::var("SUPDB_PASS_WRAP")
        .map(|w| w.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default();
    let mut cmd = match wrap.split_first() {
        Some((first, rest)) => {
            let mut c = std::process::Command::new(first);
            c.args(rest).arg(&exe);
            c
        }
        None => std::process::Command::new(&exe),
    };
    cmd.arg("one-pass")
        .arg(&spec_path)
        .envs(engines::heaps(arm, plan.bound.is_some()))
        .stdin(std::process::Stdio::null());
    #[cfg(unix)]
    if let Some(g) = &group {
        g.join_before_exec(&mut cmd);
    }
    let kills = || group.as_ref().and_then(|g| g.bound().memory_kills());
    let before = kills();
    let status = cmd
        .status()
        .map_err(|e| format!("spawning the pass's process: {e}"))?;
    let _ = std::fs::remove_file(&spec_path);
    let mark = PhaseTrace::take(dir);
    if !status.success() {
        let _ = std::fs::remove_file(&out);
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt as _;
            if status.signal() == Some(9) && killed_for_memory(before, kills()) {
                return Ok(PassOutcome::Killed(Kill {
                    arm: arm.to_string(),
                    size,
                    rep,
                    after_phase: mark.as_ref().map(|m| m.phase.clone()),
                    // None in its first phase: a group whose process has
                    // died holds none of what it died of.
                    rss_bytes: mark.as_ref().and_then(|m| m.rss_bytes),
                    cache_bytes: mark.as_ref().and_then(|m| m.cache_bytes),
                    shared_bytes: mark.as_ref().and_then(|m| m.shared_bytes),
                    utc: crate::row::utc_now(),
                    retaken: false,
                    memory: false,
                }));
            }
        }
        return Err(format!(
            "the pass of {arm} at {size} keys failed in a process of its own ({status})"
        ));
    }
    let text = std::fs::read_to_string(&out)
        .map_err(|e| format!("the pass's result for {arm} at {size} keys: {e}"))?;
    let _ = std::fs::remove_file(&out);
    serde_json::from_str(&text)
        .map(|one| PassOutcome::Done(Box::new(one)))
        .map_err(|e| format!("the pass's result for {arm}: {e}"))
}

/// A pass that stood, with what its arm held in memory beside it
/// (`memory`), where the plan has it: in a process and on a store of its
/// own, after the pass's are gone.
fn with_memory(
    outcome: PassOutcome,
    arm: &str,
    dir: &Path,
    size: u64,
    rep: usize,
    plan: &Plan,
    unbounded: &memory::CacheGroup,
) -> Result<PassOutcome, String> {
    let PassOutcome::Done(mut one) = outcome else {
        return Ok(outcome);
    };
    // The warmup's would be a pass of no cell: each has a process of its own
    // and is warmed by none.
    if plan.passes.memory && rep > 0 {
        let map_gb = lmdb_map_gb(size, plan.keys.key_len() + plan.value_size);
        one.memory = memory::in_child(arm, dir, size, rep, map_gb, plan, unbounded)?;
        let mark = PhaseTrace::take(dir);
        if one.memory.is_none() {
            one.memory_kill = Some(Kill {
                arm: arm.to_string(),
                size,
                rep,
                after_phase: mark.as_ref().map(|m| m.phase.clone()),
                rss_bytes: mark.as_ref().and_then(|m| m.rss_bytes),
                cache_bytes: mark.as_ref().and_then(|m| m.cache_bytes),
                shared_bytes: mark.as_ref().and_then(|m| m.shared_bytes),
                utc: crate::row::utc_now(),
                retaken: false,
                memory: true,
            });
        }
    }
    Ok(PassOutcome::Done(one))
}

/// The pass's own process: `bench one-pass SPEC` reads the spec its parent
/// wrote, runs the pass as the parent would have, and writes the result
/// where the spec says. The bound in the spec is attached, not owned
/// (`Bound`), so this process neither leaves the group nor removes it.
pub fn one_pass_child(spec_path: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(spec_path)
        .map_err(|e| format!("the pass's spec {}: {e}", spec_path.display()))?;
    let spec: PassSpec =
        serde_json::from_str(&text).map_err(|e| format!("the pass's spec: {e}"))?;
    debug_assert!(spec.plan.bound.as_ref().is_none_or(|b| !b.is_owned()));
    // What the bound held before the pass did anything, and this process's
    // own resident bytes: the record that the pass was given its bound
    // whole (`OnePass::bound_start_bytes`). Read before the payload, the
    // store or a thread exists.
    let start = spec.plan.bound.as_ref().map(|b| {
        (
            b.usage()
                .map_err(|e| format!("the bound at the pass's start: {e}")),
            resident_bytes(),
        )
    });
    let start = match start {
        Some((Ok(group), own)) => Some((group, own)),
        Some((Err(e), _)) => return Err(e),
        None => None,
    };
    let room = spec.plan.bound.as_ref().and_then(|b| b.room_above());
    blocks_watch(&spec.arm, spec.rep);
    crate::duet::place_sink(&spec.arm, spec.rep);
    let payload = Payload::new(spec.plan.value_size, spec.plan.compress, 0xE1);
    let seam = std::env::var(KILL_AFTER).ok();
    let trace = PhaseTrace::new(&spec.dir, &spec.arm, spec.rep, seam.as_deref());
    let mut one = one_pass(
        &spec.arm,
        &spec.dir,
        spec.size,
        spec.map_gb,
        &spec.plan,
        &payload,
        Some(trace),
    )?;
    if let Some((group, own)) = start {
        one.bound_start_bytes = Some(group);
        one.start_process_bytes = own;
        one.bound_room_above = room;
        one.malloc_heaps = malloc_heaps();
    }
    let text = serde_json::to_vec(&one).map_err(|e| format!("the pass's result: {e}"))?;
    std::fs::write(&spec.out, text)
        .map_err(|e| format!("writing the pass's result {}: {e}", spec.out.display()))
}

/// The single-threaded scans of `one_pass`, `scans` of `len` entries
/// from keys of `g`, at the keys' width `N` (`by_width`); each timed
/// alone into `op_us` where `per_op`. Inlined, as the loop was in
/// `one_pass` while the keys had one width.
#[inline(always)]
fn scan_pass<const N: usize>(
    e: &mut dyn Engine,
    km: &KeyMap,
    g: &mut KeyGen,
    scans: u64,
    len: usize,
    per_op: bool,
    op_us: &mut Vec<f64>,
) -> Result<u64, String> {
    let mut kb = [0u8; N];
    let mut bytes = 0u64;
    for _ in 0..scans {
        km.key_into(g.next(), &mut kb);
        if per_op {
            let t0 = Instant::now();
            bytes += e.range(&kb, len)? as u64;
            op_us.push(t0.elapsed().as_secs_f64() * 1e6);
        } else {
            bytes += e.range(&kb, len)? as u64;
        }
    }
    Ok(bytes)
}

/// The scan pass, `scans` of them from `g` and on to the minimum: the scans
/// made and their seconds. Every start is drawn low enough that a scan meets
/// its whole length, or the whole of a store shorter than one, so what the
/// scans hand back is known.
#[allow(clippy::too_many_arguments)]
fn scan_phase(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    km: &KeyMap,
    g: &mut KeyGen,
    scans: u64,
    plan: &Plan,
    counting: &mut Counting<'_>,
    per_op: bool,
    op_us: &mut Vec<f64>,
) -> Result<(u64, f64), String> {
    let len = plan.scan_len;
    let mut bytes = 0u64;
    let c0 = counting.begin();
    phase_mark(arm, "scan", "start");
    let t = Instant::now();
    let made = stretch(t, scans, plan.min_pass_secs, |_, more| {
        bytes += by_width!(
            km.width(),
            scan_pass::<N>(e, km, g, more, len, per_op, op_us)
        )?;
        Ok(())
    })?;
    let secs = t.elapsed().as_secs_f64();
    phase_mark(arm, "scan", "end");
    counting.end(c0, "scan", "", None, made, secs);
    answered(arm, size, "scan", bytes, made * scan_bytes(plan, size))?;
    Ok((made, secs))
}

/// What a scan of the plan's length hands back from a start `scan_keys`
/// leaves it room at.
fn scan_bytes(plan: &Plan, size: u64) -> u64 {
    (plan.scan_len as u64).min(size) * plan.value_size as u64
}

fn one_pass(
    arm: &str,
    dir: &Path,
    size: u64,
    map_gb: usize,
    plan: &Plan,
    payload: &Payload,
    trace: Option<PhaseTrace>,
) -> Result<OnePass, String> {
    // The rung's own plan: its divisor where the ratio sets it.
    let plan = &plan.at_rung(size);
    // The run's limit on a mix's length, for this process, and nothing cut
    // yet that this pass would take for its own.
    crate::cut::set(plan.pass_limit_secs);
    let _ = crate::cut::take();
    // Ordered load, then reads, scans and the mixes over it. The
    // store opens into a primed pool (`prime_fresh_pool`), as every store
    // a pass opens does. Under a bound every timed phase has its counts
    // read around it (`Counting`), and the plan's passes say which phases
    // run at all; a phase left out leaves a NaN where its rate would be.
    let passes = plan.passes;
    let km = plan.keymap(size);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // The directory first, since the counting finds the device through it.
    let mut counting = Counting::new(plan.bound.as_ref(), dir, trace)?;
    // The ordered load builds the store, so it is not stretched: a store
    // that loads in less than the minimum is loaded again, fresh into a
    // primed pool each time, until the loads together have lasted it, and
    // the last is the store every phase after reads (`repeat_until_min`).
    // Where the plan leaves the load's cell out, one load builds it.
    let load_min = if passes.load { plan.min_pass_secs } else { 0.0 };
    let c0 = counting.begin();
    let (mut e, loaded, prime_a) = repeat_until_min(dir, plan, size, load_min, |dir| {
        let mut e = engines::open_sized(
            arm,
            dir,
            &pass_sizing(plan, size, map_gb, plan.value_size as u64),
        )?;
        let stall0 = e.write_stall_us();
        let mut got = ordered_load(e.as_mut(), arm, size, plan, payload, &counting)?;
        got.stall_us = stall0
            .zip(e.write_stall_us())
            .map(|(a, b)| b.saturating_sub(a));
        Ok((e, got))
    })?;
    // A load the plan did not ask for is no cell, and neither are its counts.
    if passes.load {
        counting.end(c0, "load", "", None, size * loaded.loads, loaded.secs);
    }
    let (load_s, wrote) = (loaded.secs / loaded.loads as f64, loaded.device);
    let load_tail = Tail::of(&loaded.commits);
    let load_commit_p99_us = load_tail.p99_us;
    let load_stall_us = loaded.stall_us;
    // An engine with no ordered scan (FASTER's hash store) runs every
    // workload made of point operations and none of the scans: the scan
    // passes, the scan-bearing mix (E) and the scans after each burst
    // of the lag sweep are left out for it, and its row has no cell there.
    let can_scan = e.features().ordered_scan;
    // And an engine whose arm does not reopen a store for writing (FASTER's,
    // which does not recover from its checkpoint here) runs no recovery
    // workload, which is a store reopened after its writer was killed.
    let can_reopen = e.features().reopen_for_write;
    let mut load_background = loaded.left;
    load_background.extend(stalls_of(e.as_ref()));
    let write_buffer = e.write_buffer_bytes();
    let memtable_entries = e.memtable_entries();
    let stored = size as f64 * (plan.keys.key_len() + plan.value_size) as f64;
    // The counts that say the comparators' shapes are the ones claimed:
    // LMDB's ordered load appended, and RocksDB's store is a tree that
    // compacted (`Engine::appended`, `Engine::sst_levels`).
    let appended = e.appended().map(|a| a as f64 / size as f64);
    let sst_levels = e.sst_levels();
    let block_cache = e.block_cache_bytes();

    // The point reads: `size` of them, or the divided count out of core
    // (`Plan::divided`), each a key drawn uniformly over the loaded set.
    let reads = plan.divided(size);
    let mut read_s = f64::NAN;
    let mut p99_us = f64::NAN;
    let mut reads_made = reads;
    if passes.read {
        (reads_made, read_s) = read_phase(
            e.as_mut(),
            arm,
            size,
            &km,
            reads,
            plan.min_pass_secs,
            plan.value_size,
            &mut counting,
        )?;
        p99_us = read_latency(
            e.as_mut(),
            arm,
            size,
            &km,
            reads,
            plan.min_pass_secs,
            plan.value_size,
            &mut counting,
        )?;
    }
    // What the loaded store occupies, read after the read pass and outside
    // every clock: reads write nothing, so it is the load's store, and the
    // work the load's `sync` left standing -- supdb's flush answered with its
    // seal's files written, their fsyncs and manifest slot to come -- has had the
    // pass to land, where read straight after the `sync` it was read before
    // the slot and with the log the slot retires. Whether any stood still
    // is recorded beside it (`read_seal_in_flight` and the rest).
    //
    // Through the engine rather than over its directory, because
    // `Engine::size_bytes` is already the trait's answer to this and every
    // adapter implements it; a second walk here would be a second
    // definition of what a store weighs. Neither it nor the device bytes
    // follows from the other -- ordered ingest cut supdb's device bytes
    // from 2.63 to 1.48 per byte stored and left its 1.44 on disk exactly
    // where it was.
    let on_disk = e.size_bytes();
    let read_background = owned(e.background());

    // The same reads over each thread count, on the store as loaded and
    // with the writer idle: the single-threaded pass's operations on every
    // thread, so a pass on four threads runs about as long as the pass on
    // one and not a quarter of it -- split four ways, the smallest rung's
    // scans were over in the time a thread takes to wake. Every key was
    // loaded with one value of `value_size` bytes, and that is what each
    // thread must read back.
    let mut reads_s_threaded = Vec::with_capacity(plan.threads.len());
    for &threads in &plan.threads {
        if !passes.read_threaded {
            break;
        }
        let ops = reads * threads as u64;
        let c0 = counting.begin();
        let got = threaded(
            e.as_ref(),
            "read",
            threads,
            ops,
            size,
            &km,
            READ_THREADED_SEED,
            Op::Get,
            c0.is_some(),
            plan.min_pass_secs,
        )?;
        counting.end(
            c0,
            "read",
            &format!("_{threads}t"),
            Some(got.own),
            got.ops,
            got.secs,
        );
        let pass = format!("read on {threads} threads");
        answered(
            arm,
            size,
            &pass,
            got.bytes,
            got.ops * plan.value_size as u64,
        )?;
        reads_s_threaded.push((threads, got.ops as f64 / got.secs));
    }

    let scans = plan.divided((size / plan.scan_len as u64).max(1));
    let scan_keys = size.saturating_sub(plan.scan_len as u64).max(1);
    let mut g2 = KeyGen::new(KeyDist::Uniform, scan_keys, SCAN_SEED);
    // With `SUPDB_SCAN_OPS` set, every scan of the pass is timed on its
    // own, for every arm, and the pass line names its first scans beside
    // the rest: a pass of a hundred scans at the smallest rung is a few
    // hundred microseconds, and a first scan that builds what the pass
    // needs once is a share of it no rate shows. The clock reads around
    // every scan are a cost the rows must not carry.
    let per_op = std::env::var_os("SUPDB_SCAN_OPS").is_some();
    let mut op_us: Vec<f64> = Vec::new();
    let mut scan_s = f64::NAN;
    let mut scans_made = scans;
    if passes.scan && can_scan {
        (scans_made, scan_s) = scan_phase(
            e.as_mut(),
            arm,
            size,
            &km,
            &mut g2,
            scans,
            plan,
            &mut counting,
            per_op,
            &mut op_us,
        )?;
    }
    if per_op && !op_us.is_empty() {
        let mut sorted = op_us.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let med = sorted[sorted.len() / 2];
        let head: Vec<String> = op_us.iter().take(4).map(|u| format!("{u:.1}")).collect();
        eprintln!(
            "scanops {} size {} scans {} first {} med {:.3} max {:.1} sum_us {:.1} pass_us {:.1}",
            e.name(),
            size,
            scans_made,
            head.join("/"),
            med,
            sorted[sorted.len() - 1],
            op_us.iter().sum::<f64>(),
            scan_s * 1e6
        );
    }

    // And the scans, `size` of them a thread -- the threaded read pass's
    // count, a hundred times the single-threaded scan pass's. That pass
    // is a few milliseconds at the small rungs, and a threaded pass that
    // short is within the host's own unevenness between vCPUs: its span
    // is the slowest thread's, and the slowest thread was whichever vCPU
    // the host had shorted, for every engine alike. The read cells, tens of
    // milliseconds, are tight in every row; the scans run as long now. Every
    // start is at least `scan_len` below the top, so every scan walks
    // `scan_len` loaded entries.
    // With `SUPDB_SCAN_COUNTERS` set, the store's counters around each
    // threaded scan pass, here and after the mixes, as `SUPDB_MIX_COUNTERS`
    // reads them around a mix: one `scancounters` line a pass on stderr,
    // read before the pass and after it. The read before takes the writer's
    // upkeep home, so the pass after it meets a store nothing is filing
    // into; a probe's variable, never set for a row.
    let scan_counting = std::env::var_os("SUPDB_SCAN_COUNTERS").is_some();
    let mut scan_entries_s_threaded = Vec::with_capacity(plan.threads.len());
    for &threads in &plan.threads {
        if !passes.scan_threaded || !can_scan {
            break;
        }
        let ops = plan.divided(size) * threads as u64;
        let sc0 = scan_counting.then(|| e.counters());
        let c0 = counting.begin();
        let got = threaded(
            e.as_ref(),
            "scan",
            threads,
            ops,
            scan_keys,
            &km,
            SCAN_THREADED_SEED,
            Op::Range(plan.scan_len),
            c0.is_some(),
            plan.min_pass_secs,
        )?;
        counting.end(
            c0,
            "scan",
            &format!("_{threads}t"),
            Some(got.own),
            got.ops,
            got.secs,
        );
        if let Some(sc0) = sc0 {
            let point = format!("scan-{threads}t ops {}", got.ops);
            counters_line(
                "scancounters",
                arm,
                &point,
                (0, 0),
                (0.0, got.secs * 1e3),
                &sc0,
                &e.counters(),
            );
        }
        let pass = format!("scan on {threads} threads");
        answered(
            arm,
            size,
            &pass,
            got.bytes,
            got.ops * scan_bytes(plan, size),
        )?;
        scan_entries_s_threaded.push((threads, (got.ops * plan.scan_len as u64) as f64 / got.secs));
    }

    let rewarm_at = RewarmAt::from_env();
    let mut rewarms = 0u32;
    let mut inserted = 0u64;
    // What the passes write, held to the store before a read-through or
    // after a store's last count, so no phase is the warmer for it.
    let mut writes = Wrote::new(size, payload);
    let mix_ops = plan.divided(mix_ops_of(size));
    let mix100_ops_s = if passes.mixes {
        if rewarm_at.mixes {
            rewarms += rewarm(e.as_mut(), arm, size, &km, plan)?;
        }
        mix_family(
            e.as_mut(),
            arm,
            "mix100",
            &MIX100,
            0,
            size,
            &km,
            mix_ops,
            plan.min_pass_secs,
            &mut inserted,
            payload,
            &mut counting,
            &mut writes,
        )?
    } else {
        Vec::new()
    };

    // The threaded scans again, on the store the mixes leave: the keys
    // they updated and inserted are unsealed, so a handle's pass builds
    // the blocks it walks, where the pass on the store as loaded walks
    // clean partitions. Every start is a loaded key with a scan's length of
    // them above it and a mix writes values of the loaded size, so every
    // scan hands back what it did before the mixes. `size` scans a thread,
    // as above.
    // A probe's fold before these scans (`SUPDB_SCAN_MIXED_FOLD`,
    // `Engine::fold`): the store the mixes leave with nothing overlaid, so
    // that the scans' rate over the files the mixes' merges wrote is read
    // apart from what a scan pays for the keys left unsealed. Its time on a
    // `scanfold` line. Never set for a row.
    if passes.scan_mixed && std::env::var_os("SUPDB_SCAN_MIXED_FOLD").is_some() {
        let t = std::time::Instant::now();
        e.fold()?;
        eprintln!("scanfold {arm} ms {:.0}", t.elapsed().as_secs_f64() * 1e3);
    }
    let mut scan_mixed_threaded = Vec::with_capacity(plan.threads.len());
    for &threads in &plan.threads {
        if !passes.scan_mixed || !can_scan {
            break;
        }
        let ops = plan.divided(size) * threads as u64;
        let sc0 = scan_counting.then(|| e.counters());
        let c0 = counting.begin();
        let got = threaded(
            e.as_ref(),
            "scan-mixed",
            threads,
            ops,
            scan_keys,
            &km,
            SCAN_MIXED_SEED,
            Op::Range(plan.scan_len),
            c0.is_some(),
            plan.min_pass_secs,
        )?;
        counting.end(
            c0,
            "scan-mixed",
            &format!("_{threads}t"),
            Some(got.own),
            got.ops,
            got.secs,
        );
        if let Some(sc0) = sc0 {
            let point = format!("scan-mixed-{threads}t ops {}", got.ops);
            counters_line(
                "scancounters",
                arm,
                &point,
                (0, 0),
                (0.0, got.secs * 1e3),
                &sc0,
                &e.counters(),
            );
        }
        let pass = format!("scan-mixed on {threads} threads");
        answered(
            arm,
            size,
            &pass,
            got.bytes,
            got.ops * scan_bytes(plan, size),
        )?;
        scan_mixed_threaded.push((threads, (got.ops * plan.scan_len as u64) as f64 / got.secs));
    }

    // The second family, with YCSB's own key distributions, on the store
    // the first family and the threaded scans after it leave (`MIX100S`).
    let mix100s_ops_s = if passes.mixes_scrambled {
        if rewarm_at.scrambled {
            writes.hold(e.as_mut(), arm, size, "mix100", |k| key_of(&km, k))?;
            rewarms += rewarm(e.as_mut(), arm, size, &km, plan)?;
        }
        mix_family(
            e.as_mut(),
            arm,
            "mix100s",
            &MIX100S,
            MIX100S_SEED_SALT,
            size,
            &km,
            mix_ops,
            plan.min_pass_secs,
            &mut inserted,
            payload,
            &mut counting,
            &mut writes,
        )?
    } else {
        Vec::new()
    };

    // The cold point reads, last on this store, so that no cell timed on
    // it follows a churn of the machine's caches; in core alone, since
    // under a bound the churn's buffer would be charged to the pass's
    // group, and out of core every first touch is the device's anyway;
    // and on a machine whose last-level cache was read.
    if passes.read_cold && plan.bound.is_none() && cold_cache_bytes().is_none() {
        eprintln!("coldread {arm} {size}: left out, the machine read no last-level cache");
    }
    let mut cold_refused = None;
    let read_cold_s = if cold_reads_run(&passes, plan) {
        let c0 = counting.begin();
        let cell = match cold_cell_seam(arm) {
            Some(cell) => cell,
            None => cold_reads(e.as_mut(), arm, size, &km, plan, &mut churn_before_cold)?,
        };
        match cell {
            ColdCell::Read(got) => {
                counting.end(c0, COLD_WORKLOAD, "", None, got.reads, got.secs);
                eprintln!(
                    "coldread {arm} {size}: {:.0} ns a get cold, {:.0} unchurned, \
                     cold slower in {} of {} rounds of {} gets; unchurned: {}; cold: {}{}",
                    got.cold_ns,
                    got.unchurned_ns,
                    got.slower,
                    got.rounds,
                    got.round,
                    got.unchurned_window,
                    got.cold_window,
                    got.first.as_ref().map_or(String::new(), |f| format!(
                        "; taken again, the attempt before it slower in {}, {:.0} ns against {:.0}, \
                         unchurned: {}",
                        f.slower, f.cold_ns, f.unchurned_ns, f.unchurned_window
                    ))
                );
                got.reads as f64 / got.secs
            }
            // A cell that cannot say its reads were cold is no sample of
            // them, and no reason to end the run: it is left out, named
            // with its counts, and the gate reads whether every rep of the
            // arm's rung said the same (`cold_reads`).
            ColdCell::Refused(r) => {
                counting.end(c0, COLD_WORKLOAD, "", None, r.last.reads, r.last.secs);
                eprintln!("coldread {arm} {size}: refused, no sample: {}", r.words);
                cold_refused = Some(r.named(arm, size, 0));
                f64::NAN
            }
        }
    } else {
        f64::NAN
    };

    // A pass opens two stores -- this one, and a fresh one below for the
    // shuffled load and the lag sweep -- so the counts of the first are
    // taken before it goes. Read from the second alone they described the
    // lag store and nothing else: no reader handle scans there, so they
    // said no read ever took a canonical form when the question had not
    // been asked of the store where the reads happen.
    let mut counters = e.counters();
    writes.hold(e.as_mut(), arm, size, "the mixes", |k| key_of(&km, k))?;
    drop(e);
    release_freed_memory();
    let _ = std::fs::remove_dir_all(dir);

    // The second store, for the shuffled load and the lag sweep, built
    // only when one of them runs: the same keys in a shuffled order, on a
    // fresh store, into a primed pool again.
    let mut scan_lag = Vec::with_capacity(LAG_PCT.len());
    let mut burst_lag = Vec::with_capacity(LAG_PCT.len());
    let mut prime_b = f64::NAN;
    let mut shuf_s = f64::NAN;
    let mut snapshot_held = None;
    let mut shuffled_commit_p99_us = f64::NAN;
    let mut shuffled_bpb = f64::NAN;
    let mut shuffled_commits = None;
    // An arm that writes once and in order takes neither: its shuffled
    // load is left the NaN a phase not run leaves, and a sweep asked of it
    // is refused by its first update.
    let mut beside = None;
    let mut paced = Vec::new();
    let mut shuffled_stall_us = None;
    let mut shuffled_background = Vec::new();
    if (passes.load && !engines::write_once(arm))
        || passes.lag
        || passes.beside
        || passes.beside_paced
    {
        // Loaded again to the minimum as the first store is, the last
        // load the store the sweep and the rewrite beside it stand on.
        let shuffled_min = if passes.load { plan.min_pass_secs } else { 0.0 };
        let c0 = counting.begin();
        let (mut e, loaded, prime) = repeat_until_min(dir, plan, size, shuffled_min, |dir| {
            let mut e = engines::open_sized(
                arm,
                dir,
                &pass_sizing(plan, size, map_gb, plan.value_size as u64),
            )?;
            let stall0 = e.write_stall_us();
            let mut got = shuffled_load(e.as_mut(), arm, size, plan, payload, &counting)?;
            got.stall_us = stall0
                .zip(e.write_stall_us())
                .map(|(a, b)| b.saturating_sub(a));
            Ok((e, got))
        })?;
        if passes.load {
            counting.end(
                c0,
                "load-shuffled",
                "",
                None,
                size * loaded.loads,
                loaded.secs,
            );
        }
        prime_b = prime;
        shuf_s = loaded.secs / loaded.loads as f64;
        let tail = Tail::of(&loaded.commits);
        shuffled_commit_p99_us = tail.p99_us;
        if passes.load {
            shuffled_bpb = loaded.device.map_or(f64::NAN, |w| w.device as f64 / stored);
        }
        shuffled_commits = Some(tail.n);
        shuffled_stall_us = loaded.stall_us;
        shuffled_background = loaded.left;
        shuffled_background.extend(stalls_of(e.as_ref()));
        // What the shuffled load freed, returned before the sweep: its
        // merges at ten million keys left 742 MB of freed memory in the
        // allocator's arenas, the engine holding 11 of it, and under a
        // bound of 1 GiB the sweep's full rewrite put the process's
        // anonymous bytes over the bound with the engine's own at a
        // quarter of them. A pass is measured on the memory it needs, not
        // on what the pass before it left.
        release_freed_memory();
        let mut writes = Wrote::new(size, payload);
        if passes.lag {
            rewarms += lag_sweep(
                e.as_mut(),
                arm,
                dir,
                size,
                scans,
                scan_keys,
                plan,
                payload,
                &mut counting,
                &mut scan_lag,
                &mut burst_lag,
                rewarm_at.lag,
                &mut writes,
            )?;
        }
        // The tails beside the segment work, last on this store, so that
        // no cell before it is of a store it rewrote.
        if passes.beside && !engines::write_once(arm) {
            let (e, c) = (e.as_mut(), &mut counting);
            let got = beside_rewrite_priced(e, arm, size, plan, payload, c)?;
            let made = got.updates;
            writes.owe(move |wrote| beside_writes(size, made, wrote));
            beside = Some(got);
        }
        if passes.beside_paced && !engines::write_once(arm) {
            for offered in BESIDE_RATES {
                let (e, c) = (e.as_mut(), &mut counting);
                let r = &mut rewarms;
                let got = beside_paced(e, arm, size, plan, payload, c, offered, r)?;
                let made = got.got.updates;
                writes.owe(move |wrote| beside_writes(size, made, wrote));
                paced.push(got);
            }
        }
        for (name, v) in e.counters() {
            match counters.iter_mut().find(|(n, _)| *n == name) {
                Some((_, had)) => *had += v,
                None => counters.push((name, v)),
            }
        }
        writes.hold(e.as_mut(), arm, size, "the bursts", |k| key_of(&km, k))?;
        // Last on this store and after its counts are read, since it
        // rewrites the store once more under a snapshot and times nothing;
        // in core alone, since what the snapshot keeps under a bound is
        // what a pass's group is killed for; and on Linux alone, since
        // both its quantities are read from `/proc` -- the files removed
        // and still held (`held_deleted_bytes`) and the anonymous bytes --
        // and read zero elsewhere, a hold that held nothing.
        if holds_a_snapshot(plan) {
            snapshot_held = snapshot_hold(e.as_mut(), arm, dir, size, &km, plan, payload)?;
        }
        drop(e);
        release_freed_memory();
    }

    // The threaded mixes, on a store of their own that the ordered load
    // fills and syncs: a cell of theirs is then the same cell whichever
    // other passes ran, where on the first store it would be of whatever
    // the mixes before it had left. Each on one thread and then on each
    // count, the threaded reads' operations a thread. Every key they draw
    // was loaded and every write is an update of a value of `value_size`
    // bytes, so every read must hand back exactly that, as the threaded
    // reads' must. In memory only: no count is read around them, so a
    // bounded row carries none.
    let mut mix_threaded = Vec::new();
    if passes.threaded_runs(arm) && plan.bound.is_none() {
        prime_fresh_pool(prime_bytes_for(size, plan.bound_bytes()))?;
        // The lag store's files are still here where that store was built.
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let mut e = engines::open_sized(arm, dir, &threads_sizing(plan, size, map_gb))?;
        load(e.as_mut(), size, plan, payload, Batch::flush, |i| i)?;
        release_freed_memory();
        let per_thread = plan.divided(size);
        let mut writes = Wrote::new(size, payload);
        for (i, &(name, mix, dist)) in THREADED.iter().enumerate() {
            for threads in std::iter::once(1).chain(plan.threads.iter().copied()) {
                let ops = per_thread * threads as u64;
                let seed = THREADED_MIX_SEED ^ ((i as u64) << 8) ^ threads as u64;
                counting.start_cpu();
                let got = threaded_mix(
                    e.as_mut(),
                    &format!("threads-{name}"),
                    threads,
                    ops,
                    size,
                    &km,
                    seed,
                    mix,
                    dist,
                    payload,
                    plan.min_pass_secs,
                )?;
                // No count is read around them, but their operations, their
                // seconds and their CPU are recorded as every timed phase's
                // are.
                counting.end(
                    None,
                    &format!("threads-{name}"),
                    &format!("_{threads}t"),
                    None,
                    got.ops,
                    got.secs,
                );
                let want = got.reads * plan.value_size as u64;
                if got.bytes != want {
                    return Err(format!(
                        "{arm} at {size}: threads-{name} on {threads} threads read back {} bytes \
                         over {} reads of keys the store holds at {} bytes each; \
                         a mix over a different store is not a measurement",
                        got.bytes, got.reads, plan.value_size
                    ));
                }
                mix_threaded.push((name.to_string(), threads, got.ops as f64 / got.secs));
                let each = got.each;
                writes.owe(move |wrote| threads_writes(size, seed, mix, dist, each, wrote));
            }
        }
        writes.hold(e.as_mut(), arm, size, "the threads' mixes", |k| {
            key_of(&km, k)
        })?;
        drop(e);
        release_freed_memory();
        let _ = std::fs::remove_dir_all(dir);
    }

    // Keys of several values, and at a release the held-out workload, each
    // on a store of its own: what the store is named for, and a shape no
    // default was chosen on (`multi`). An arm that writes once and in
    // order takes neither.
    let mut multi_got = None;
    let mut heldout_got = None;
    for (on, shape, workload, slot) in [
        (
            passes.multi,
            multi::multi(plan.value_size),
            MULTI_WORKLOAD,
            &mut multi_got,
        ),
        (
            passes.heldout,
            multi::HELDOUT,
            HELDOUT_WORKLOAD,
            &mut heldout_got,
        ),
    ] {
        // An arm of one value a key is given each value under the key
        // and its round, twenty bytes, and an arm of a fixed record takes
        // none of those (`engines::takes_record`).
        if !on
            || engines::write_once(arm)
            || !engines::takes_record(arm, plan.keys.key_len() + 4, shape.mean_size() as usize)
        {
            continue;
        }
        // An engine sized to its store is told the values it will hold:
        // under an engine of one value a key, each is an entry of its own,
        // and LMDB's map holds the workload's records, not the plan's.
        let map_gb = workload_map_gb(map_gb, size, plan, &shape);
        // Its keys are the workload's, with the four bytes of a value's
        // round under an engine of one value a key.
        let key = shape.keys.unwrap_or(plan.keys).key_len() as u64 + 4;
        let prefix = if engines::multimap_form(arm) {
            key - 4
        } else {
            0
        };
        let sizing = engines::Sizing {
            key,
            prefix,
            ..pass_sizing(plan, size, map_gb, shape.mean_size())
        };
        // The appends build the store, so they are not stretched: a store
        // shorter to build than the minimum is built again, each time
        // fresh into a primed pool, until the appends together have lasted
        // it, and the last is the one read (`repeat_until_min`).
        let c0 = counting.begin();
        let (mut e, (form, values, append_s), _) =
            repeat_until_min(dir, plan, size, plan.min_pass_secs, |dir| {
                let mut e = engines::open_sized(arm, dir, &sizing)?;
                let got = counting.spent(|| {
                    multi::append(
                        e.as_mut(),
                        arm,
                        size,
                        plan,
                        &shape,
                        engines::multimap_form(arm),
                    )
                })?;
                Ok((e, got))
            })?;
        counting.end(c0, &append_phase(workload), "", None, values, append_s);
        let c1 = counting.begin();
        let reads = plan.divided(shape.keys_for(size));
        let mut read = |reads, clocked| {
            multi::read(
                e.as_mut(),
                arm,
                size,
                reads,
                plan,
                &shape,
                form,
                clocked,
                plan.min_pass_secs,
            )
        };
        let (made, read_s, _) = read(reads, false)?;
        counting.end(c1, workload, ONE_THREAD, None, made, read_s);
        // How long a read takes, in a pass of its own, as `read`'s.
        let c2 = counting.begin();
        let (timed, timed_s, read_p99_us) = read(reads.min(LATENCY_READS), true)?;
        let latency = latency_phase(workload);
        counting.end(c2, &latency, "", None, timed, timed_s);
        // This store's own: the counters above are the first store's.
        for (name, n) in e.counters() {
            match (workload, name) {
                (MULTI_WORKLOAD, "fills") => counters.push(("multi_fills", n)),
                (MULTI_WORKLOAD, "fill_ends") => counters.push(("multi_fill_ends", n)),
                _ => {}
            }
        }
        *slot = Some(Multi {
            appends_s: values as f64 / append_s,
            reads_s: made as f64 / read_s,
            read_p99_us,
        });
        drop(e);
        release_freed_memory();
        let _ = std::fs::remove_dir_all(dir);
    }

    // The ordered load as puts, on a store of its own, made again until the
    // loads together have lasted the minimum as the first store's are.
    let mut load_put_got = None;
    if passes.load_put && !engines::write_once(arm) {
        let c0 = counting.begin();
        let (e, loaded, _) = repeat_until_min(dir, plan, size, plan.min_pass_secs, |dir| {
            let mut e = engines::open_sized(
                arm,
                dir,
                &pass_sizing(plan, size, map_gb, plan.value_size as u64),
            )?;
            let (secs, _, commits) = counting
                .spent(|| load(e.as_mut(), size, plan, payload, Batch::flush_updates, |i| i))?;
            let got = Loaded {
                loads: 1,
                secs,
                device: None,
                commits,
                stall_us: None,
                left: Vec::new(),
            };
            Ok((e, got))
        })?;
        counting.end(
            c0,
            LOAD_PUT_WORKLOAD,
            "",
            None,
            size * loaded.loads,
            loaded.secs,
        );
        let tail = Tail::of(&loaded.commits);
        load_put_got = Some(LoadPut {
            ops_s: (size * loaded.loads) as f64 / loaded.secs,
            commit_p99_us: tail.p99_us,
            commits: tail.n,
        });
        drop(e);
        release_freed_memory();
        let _ = std::fs::remove_dir_all(dir);
    }

    // YCSB's workloads, on a store loaded for them and another for E.
    let mut ycsb1_ops_s = Vec::new();
    if passes.ycsb && !engines::write_once(arm) {
        let sizing = engines::Sizing {
            key: 16,
            ..pass_sizing(plan, size, map_gb, plan.value_size as u64)
        };
        for mixes in ycsb::STORES {
            if !can_scan && mixes.iter().all(ycsb::Mix::scans) {
                continue;
            }
            prime_fresh_pool(prime_bytes_for(size, plan.bound_bytes()))?;
            let _ = std::fs::remove_dir_all(dir);
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            let mut e = engines::open_sized(arm, dir, &sizing)?;
            let mut store = ycsb::Store::load(e.as_mut(), arm, size, plan.batch, payload)?;
            for m in mixes {
                let c0 = counting.begin();
                let bound = ycsb::BOUND_SECS.max(plan.min_pass_secs);
                let ran = store.run(m, size, plan.min_pass_secs, bound)?;
                let name = format!("{}-{}", ycsb::FAMILY, m.letter);
                counting.end(c0, &name, "", None, ran.ops, ran.secs);
                ycsb1_ops_s.push((m.letter, ran.ops as f64 / ran.secs));
            }
            store.hold_values()?;
            drop(e);
            release_freed_memory();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    // The recovery workloads, each on a store of its own: the ordered
    // load's batches and then the shuffled load's, committed by a process
    // that is killed where the last was acknowledged, and the store it
    // left opened here (`recover_store`).
    let mut recovered = None;
    if passes.recover && can_reopen {
        recovered = Some(Box::new([
            recover_store(arm, dir, size, map_gb, plan, false)?,
            recover_store(arm, dir, size, map_gb, plan, true)?,
        ]));
    }

    // The reads of keys that are not there, on a store of their own and
    // last, so that no pass of a row comes after a store it did not before.
    let mut absent_s = Vec::new();
    if passes.read_absent {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        prime_fresh_pool(prime_bytes_for(size, plan.bound_bytes()))?;
        let sizing = pass_sizing(plan, size, map_gb, plan.value_size as u64);
        let mut e = engines::open_sized(arm, dir, &sizing)?;
        let km = absent::keymap(plan.keys, size);
        by_width!(
            km.width(),
            load_absent::<N>(e.as_mut(), size, &km, plan.batch, payload)
        )?;
        for threads in absent_threads(&plan.threads, crate::duet::on()) {
            let c0 = counting.begin();
            let got = threaded(
                e.as_ref(),
                absent::WORKLOAD,
                threads,
                reads * threads as u64,
                absent::draws(size),
                &km,
                READ_ABSENT_SEED,
                Op::Absent,
                c0.is_some(),
                plan.min_pass_secs,
            )?;
            let suffix = format!("_{threads}t");
            counting.end(
                c0,
                absent::WORKLOAD,
                &suffix,
                Some(got.own),
                got.ops,
                got.secs,
            );
            absent::found_nothing(arm, size, threads, got.bytes)?;
            absent_s.push((threads, got.ops as f64 / got.secs));
        }
        drop(e);
        release_freed_memory();
        let _ = std::fs::remove_dir_all(dir);
    }

    Ok(OnePass {
        cut: crate::cut::take(),
        recovered,
        snapshot_held,
        beside_paced: paced,
        bound_start_bytes: None,
        start_process_bytes: None,
        bound_room_above: None,
        malloc_heaps: None,
        appended_per_record: appended.filter(|_| passes.load),
        sst_levels: sst_levels.filter(|_| passes.load),
        block_cache,
        load_stall_us: load_stall_us.filter(|_| passes.load),
        shuffled_stall_us: shuffled_stall_us.filter(|_| passes.load),
        write_buffer: write_buffer.filter(|_| passes.load),
        memtable_entries: memtable_entries.filter(|_| passes.load),
        load_background: if passes.load {
            load_background
        } else {
            Vec::new()
        },
        shuffled_background: if passes.load {
            shuffled_background
        } else {
            Vec::new()
        },
        read_background: if passes.load {
            read_background
        } else {
            Vec::new()
        },
        load_commits: passes.load.then_some(load_tail.n),
        shuffled_commits: shuffled_commits.filter(|_| passes.load),
        load_commit_p99_us: if passes.load {
            load_commit_p99_us
        } else {
            f64::NAN
        },
        shuffled_commit_p99_us: if passes.load {
            shuffled_commit_p99_us
        } else {
            f64::NAN
        },
        beside,
        multi: multi_got,
        load_put: load_put_got,
        absent_s,
        memory: None,
        memory_kill: None,
        heldout: heldout_got,
        store_to_bound: plan.store_to_bound(size),
        ops_div: plan.bound.is_some().then_some(plan.ops_div),
        prime_us_per_page: prime_a.max(prime_b),
        rewarms,
        load_ops_s: if passes.load {
            size as f64 / load_s
        } else {
            f64::NAN
        },
        load_bpb: match wrote {
            Some(w) if passes.load => w.device as f64 / stored,
            _ => f64::NAN,
        },
        load_handed_bpb: match wrote.and_then(|w| w.handed) {
            Some(h) if passes.load => h as f64 / stored,
            _ => f64::NAN,
        },
        load_fs_bpb: match wrote.and_then(|w| w.handed.map(|h| (w.device, h))) {
            Some((d, h)) if passes.load => (d as f64 - h as f64) / stored,
            _ => f64::NAN,
        },
        disk_bpb: if passes.load {
            on_disk as f64 / stored
        } else {
            f64::NAN
        },
        shuffled_bpb,
        shuffled_ops_s: if passes.load {
            size as f64 / shuf_s
        } else {
            f64::NAN
        },
        scan_lag,
        burst_lag,
        reads_s: reads_made as f64 / read_s,
        p99_us,
        scan_entries_s: (scans_made * plan.scan_len as u64) as f64 / scan_s,
        read_cold_s,
        cold_refused,
        reads_s_threaded,
        scan_entries_s_threaded,
        mix100_ops_s,
        mix100s_ops_s,
        ycsb1_ops_s,
        scan_mixed_threaded,
        mix_threaded,
        counters: counters
            .into_iter()
            .map(|(n, v)| (n.to_string(), v))
            .collect(),
        phase_counts: counting.out,
        phase_ops: counting.ops,
        phase_secs: counting.secs,
        phase_cpu: counting.cpu,
    })
}

/// The recovery workloads' names: the store a process loaded in key order
/// and was killed over, and the one it loaded shuffled.
pub const RECOVER: &str = "recover";
pub const RECOVER_SHUFFLED: &str = "recover-shuffled";

/// What the crash load's process prints once its last batch is
/// acknowledged and its tail staged: the line its parent kills it on.
const CRASH_READY: &str = "crash-load: staged";

/// The crash load's spec, as its parent writes it and as its own process
/// reads it (`crash_load`, `crash_load_child`).
#[derive(Serialize)]
struct CrashSpecRef<'a> {
    arm: &'a str,
    dir: &'a Path,
    size: u64,
    sizing: engines::Sizing,
    batch: usize,
    value_size: usize,
    compress: f64,
    shuffled: bool,
    keys: KeyShape,
}

#[derive(Deserialize)]
struct CrashSpec {
    arm: String,
    dir: PathBuf,
    size: u64,
    sizing: engines::Sizing,
    batch: usize,
    value_size: usize,
    compress: f64,
    shuffled: bool,
    #[serde(default)]
    keys: KeyShape,
}

/// The key the load's `i`-th record carries: `i` in key order, and its
/// place in the shuffled load's permutation.
fn load_key(perm: Option<&Permutation>, i: u64) -> u64 {
    perm.map_or(i, |p| p.at(i))
}

/// The crash load's own process, `bench crash-load SPEC`: a fresh store
/// of the arm's, the load's batches committed one by one under the arm's
/// guarantee -- the same keys, values and batches as `load`, in key order
/// or shuffled, and no sync behind the last -- then one batch more of keys
/// above them staged and not committed (`Engine::stage_batch`), and the
/// line that says so. It never returns: its parent kills it there, with
/// the store open, every batch acknowledged and the tail in its memory,
/// which is the crash the recovery workloads recover from.
pub fn crash_load_child(spec_path: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(spec_path)
        .map_err(|e| format!("the crash load's spec {}: {e}", spec_path.display()))?;
    let spec: CrashSpec =
        serde_json::from_str(&text).map_err(|e| format!("the crash load's spec: {e}"))?;
    let payload = Payload::new(spec.value_size, spec.compress, 0xE1);
    std::fs::create_dir_all(&spec.dir).map_err(|e| e.to_string())?;
    let mut e = engines::open_sized(&spec.arm, &spec.dir, &spec.sizing)?;
    let perm = spec.shuffled.then(|| Permutation::new(spec.size, 0x5EED));
    let km = KeyMap::new(spec.keys, spec.size);
    by_width!(
        km.width(),
        crash_load_into::<N>(e.as_mut(), &km, &spec, perm.as_ref(), &payload)
    )?;
    let mut out = std::io::stdout();
    writeln!(out, "{CRASH_READY}").map_err(|e| e.to_string())?;
    out.flush().map_err(|e| e.to_string())?;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

/// The crash load's batches at the keys' width `N` (`by_width`): every
/// key loaded and the tail staged.
fn crash_load_into<const N: usize>(
    e: &mut dyn Engine,
    km: &KeyMap,
    spec: &CrashSpec,
    perm: Option<&Permutation>,
    payload: &Payload,
) -> Result<(), String> {
    let mut vrng = Rng::new(0xE1);
    let mut buf = Batch::with_capacity(spec.batch, payload.value_size());
    let mut kb = [0u8; N];
    for i in 0..spec.size {
        km.key_into(load_key(perm, i), &mut kb);
        buf.push_key(&kb, payload.get(&mut vrng));
        if buf.len() == spec.batch {
            buf.flush(e)?;
        }
    }
    buf.flush(e)?;
    for i in spec.size..spec.size + spec.batch as u64 {
        km.key_into(i, &mut kb);
        buf.push_key(&kb, payload.get(&mut vrng));
    }
    buf.stage(e)
}

/// A store at `dir` as a crash leaves it: this binary again, `bench
/// crash-load SPEC`, killed with SIGKILL the moment it says its last
/// batch is acknowledged and its tail staged. A process's death and not
/// a machine's: what the process had handed the kernel is there, synced
/// or not, and the page cache is as it left it.
fn crash_load(
    arm: &str,
    dir: &Path,
    size: u64,
    map_gb: usize,
    plan: &Plan,
    shuffled: bool,
) -> Result<(), String> {
    use std::io::BufRead as _;
    let spec_path = PathBuf::from(format!("{}.crash.json", dir.display()));
    let spec = CrashSpecRef {
        arm,
        dir,
        size,
        sizing: pass_sizing(plan, size, map_gb, plan.value_size as u64),
        batch: plan.batch,
        value_size: plan.value_size,
        compress: plan.compress,
        shuffled,
        keys: plan.keys,
    };
    let text = serde_json::to_vec(&spec).map_err(|e| format!("the crash load's spec: {e}"))?;
    std::fs::write(&spec_path, text).map_err(|e| format!("writing the crash load's spec: {e}"))?;
    let exe = std::env::current_exe().map_err(|e| format!("this binary's own path: {e}"))?;
    let mut child = std::process::Command::new(&exe)
        .arg("crash-load")
        .arg(&spec_path)
        .envs(engines::heaps(arm, plan.bound.is_some()))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawning the crash load's process: {e}"))?;
    let mut lines = std::io::BufReader::new(child.stdout.take().expect("a piped stdout"));
    let mut line = String::new();
    let ready = loop {
        line.clear();
        match lines.read_line(&mut line) {
            Ok(0) | Err(_) => break false,
            Ok(_) if line.trim_end() == CRASH_READY => break true,
            Ok(_) => {}
        }
    };
    // `Child::kill` is SIGKILL: nothing of the process runs after it, no
    // drop and no close.
    let _ = child.kill();
    let status = child
        .wait()
        .map_err(|e| format!("the crash load's process: {e}"))?;
    let _ = std::fs::remove_file(&spec_path);
    if !ready {
        return Err(format!(
            "the crash load of {arm} at {size} keys ended before its batches were acknowledged ({status})"
        ));
    }
    Ok(())
}

/// A reopened store held to what its dead writer was acknowledged
/// (`recover_store`): the batches it does not hold, the newest of them,
/// or the refusal of a store nobody was promised. A batch is read by every
/// key of it, each held to the value the writer drew for it; under a memory
/// bound by its first and its last, since the store is then larger than the
/// memory it is read through. The refusals: a value that is not the one
/// written; a batch in part; a batch held behind one that is not, since what
/// a crash takes is a tail; any batch missing from a durable arm's store; a
/// key of the staged tail; and a timed read of the last committed key, `got`
/// bytes, that does not agree with what this read of the last batch.
fn unrecovered_w<const N: usize>(
    e: &mut dyn Engine,
    who: &str,
    size: u64,
    plan: &Plan,
    perm: Option<&Permutation>,
    durable: bool,
    got: usize,
) -> Result<u64, String> {
    let mut kb = [0u8; N];
    let km = plan.keymap(size);
    let batch = plan.batch as u64;
    let batches = size.div_ceil(batch);
    // The values as the writer drew them (`crash_load_into`).
    let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
    let mut vrng = Rng::new(0xE1);
    // The first batch the store does not hold; `batches` while it holds
    // every one so far.
    let mut held = batches;
    for b in 0..batches {
        let (first, last) = (b * batch, ((b + 1) * batch).min(size) - 1);
        let (mut asked, mut there) = (0u64, 0u64);
        for i in first..=last {
            let value = payload.get(&mut vrng);
            if plan.bound.is_some() && i != first && i != last {
                continue;
            }
            km.key_into(load_key(perm, i), &mut kb);
            asked += 1;
            if e.holds(&kb, value)? {
                there += 1;
            } else {
                let n = e.get(&kb)?;
                if n != 0 {
                    return Err(format!(
                        "{who} holds {n} bytes for the key loaded at {i}, in batch {b}, and not \
                         the {} written for it",
                        plan.value_size
                    ));
                }
            }
        }
        if there == asked {
            if held != batches {
                return Err(format!(
                    "{who} holds batch {b} and not batch {held} before it"
                ));
            }
        } else if there == 0 {
            held = held.min(b);
        } else {
            return Err(format!(
                "{who} holds batch {b} in part: {there} of the {asked} keys read of it"
            ));
        }
    }
    let lost = batches - held;
    if durable && lost > 0 {
        return Err(format!(
            "{who} lost {lost} of the {batches} batches a durable arm acknowledged before the \
             kill, from batch {held}"
        ));
    }
    let hit = got == plan.value_size;
    if hit != (lost == 0) || (!hit && got != 0) {
        return Err(format!(
            "{who} read {got} bytes for the last key committed before the kill, with {lost} of \
             {batches} batches not held"
        ));
    }
    for i in size..size + batch {
        km.key_into(i, &mut kb);
        let n = e.get(&kb)?;
        if n != 0 {
            return Err(format!(
                "{who} read {n} bytes for key {i} of the tail that was staged and never committed"
            ));
        }
    }
    Ok(lost)
}

/// `unrecovered_w` at the keys' width, chosen once.
fn unrecovered(
    e: &mut dyn Engine,
    who: &str,
    size: u64,
    plan: &Plan,
    perm: Option<&Permutation>,
    durable: bool,
    got: usize,
) -> Result<u64, String> {
    by_width!(
        plan.keys.key_len(),
        unrecovered_w::<N>(e, who, size, plan, perm, durable, got)
    )
}

/// One recovery workload: the store a killed process left (`crash_load`),
/// opened under the arm's own options with the clock around the open, and
/// then around one point read of the last key the process committed. The
/// open draws its tables from a primed pool, as every store a pass opens
/// does.
///
/// Then, outside the clock, the store is held to what was acknowledged, a
/// batch at a time: every key of it with the bytes written for it, and under
/// a memory bound its first and its last key. Under either guarantee the
/// batches it holds are a prefix of the ones acknowledged, each whole, and
/// no key of the staged tail is there: a batch in part, a batch behind a
/// missing one, or a tail that came back is a store nobody was promised,
/// and fails the pass. A durable arm holds every batch, or fails it. A
/// buffered arm promised the device nothing, and what a process's death
/// costs it is the engine's to say: LMDB and RocksDB hand every commit to
/// the kernel, where it outlives the process, and supdb's ordered ingest
/// keeps a commit in the writer's buffer until a write piece is whole. So
/// the batches a buffered arm's store does not hold are counted and
/// recorded (`unrecovered_batches`), and its first read is recorded only
/// where it found the key. An arm of the memory guarantee promised less
/// again, nothing of a commit until a sync or a checkpoint, and is counted
/// the same way: the held log's arm loses every batch no seal's manifest
/// covered and no spill wrote, which is its whole shuffled load at a rung
/// that seals nothing, and that is the quantity and no failure.
fn recover_store_w<const N: usize>(
    arm: &str,
    dir: &Path,
    size: u64,
    map_gb: usize,
    plan: &Plan,
    shuffled: bool,
) -> Result<Recovered, String> {
    let workload = if shuffled { RECOVER_SHUFFLED } else { RECOVER };
    let durable = engines::guarantee(arm) == Some(Guarantee::Durable);
    let _ = std::fs::remove_dir_all(dir);
    crash_load(arm, dir, size, map_gb, plan, shuffled)?;
    let perm = shuffled.then(|| Permutation::new(size, 0x5EED));
    let mut kb = [0u8; N];
    plan.keymap(size)
        .key_into(load_key(perm.as_ref(), size.saturating_sub(1)), &mut kb);
    prime_fresh_pool(prime_bytes_for(size, plan.bound_bytes()))?;
    phase_mark(arm, workload, "start");
    let t = Clock::start();
    let mut e = engines::reopen_sized(
        arm,
        dir,
        &pass_sizing(plan, size, map_gb, plan.value_size as u64),
    )?;
    let open_s = t.elapsed().as_secs_f64();
    let replayed = e
        .replayed()
        .map(|r| [r.log_bytes, r.table_bytes, r.seal_threshold]);
    let t = Clock::start();
    let got = e.get(&kb)?;
    let first_s = t.elapsed().as_secs_f64();
    phase_mark(arm, workload, "end");
    let who = format!("{arm} at {size}: {workload}");
    let lost = unrecovered(e.as_mut(), &who, size, plan, perm.as_ref(), durable, got)?;
    let hit = got == plan.value_size;
    drop(e);
    release_freed_memory();
    // The crashed writer's open and this one ran under the pass's sizing
    // both, as the opens of every other workload do.
    engines::opened_alike(arm, dir)?;
    // The recovered store opened again cold, under the arm's own options
    // and, for a supdb arm, with the check of the key sections off and
    // with it made at a piece's first read, in an order that turns from
    // one recovery to the next; each reads back the key the timed read
    // read, the same answer or the open is refused. Each open is of a copy
    // of the store as the recovery left it (`cold_open`): an open writes
    // -- an index's facts, a partition walked clean said in a slot, a
    // close's promotion -- and the next open timed over what the last one
    // wrote reads another store than the one its column names.
    let turn = COLD_ORDER.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as usize;
    let supdb_arm = arm.starts_with("supdb");
    let checks = [
        None,
        Some(supdb::KeyCheck::Never),
        Some(supdb::KeyCheck::AtFirstRead),
    ];
    let (mut cold, mut cold_noverify, mut cold_firstread) = (None, None, None);
    for i in 0..checks.len() {
        let check = checks[(turn + i) % checks.len()];
        if check.is_some() && !supdb_arm {
            continue;
        }
        let c = cold_open(
            arm,
            dir,
            &pass_sizing(plan, size, map_gb, plan.value_size as u64),
            check,
            &kb,
            got,
        )?;
        match check {
            None => cold = c,
            Some(supdb::KeyCheck::Never) => cold_noverify = c,
            Some(_) => cold_firstread = c,
        }
    }
    let _ = std::fs::remove_dir_all(dir);
    Ok(Recovered {
        open_ms: open_s * 1e3,
        first_read_us: hit.then_some(first_s * 1e6),
        unrecovered_batches: (!durable).then_some(lost),
        cold,
        cold_noverify,
        cold_firstread,
        replayed,
    })
}

/// The workload of `snapshot_hold`'s cell.
pub const SNAPSHOT_HOLD: &str = "snapshot-hold";

/// The most rewrites `snapshot_hold` makes with nothing held.
const HOLD_CONTROLS: usize = 6;

/// How far apart two growths of the store's files may be and agree
/// (`snapshot_hold`), in bytes a byte stored; and so how far under nothing a
/// snapshot may read as keeping.
pub(crate) const HOLD_SLACK: f64 = 0.05;

/// The same of the process's memory, which an allocator moves by megabytes
/// between two rewrites of one store.
const HOLD_SLACK_MEMORY: f64 = 0.5;

/// The looks `held_still` takes at most, a millisecond apart.
const HELD_LOOKS: usize = 100;

/// The bytes of the files a store removed and still holds, once it gives no
/// more of them back: supdb's own thread lets go the last mapping of a file a
/// merge replaced, and `settle` does not wait for it. None are left, or what
/// is left stood still for the second half of `HELD_LOOKS` looks; `None` where
/// it did not.
fn held_still(look: &mut dyn FnMut() -> u64) -> Option<u64> {
    let (mut now, mut same) = (look(), 0);
    for _ in 1..HELD_LOOKS {
        if now == 0 {
            return Some(0);
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
        let next = look();
        same = if next == now { same + 1 } else { 0 };
        now = next;
    }
    (now == 0 || same >= HELD_LOOKS / 2).then_some(now)
}

/// What a snapshot held across a rewrite of the store keeps, on the store
/// the lag sweep leaves: the store rewritten, every key updated once in key
/// order in the plan's batches, with nothing held (the control) until two
/// rewrites in a row grow its files by nothing, or `HOLD_CONTROLS` of them,
/// and once more with a snapshot held from its start (`Engine::hold_snapshot`).
///
/// A snapshot keeps what the engine replaced while it was held, a merge's
/// output that the next merge replaced among it, so what a rewrite leaves
/// follows how many merges ran beside it. Each batch's background work is
/// joined before the next (`Engine::background`, `Engine::settle`), and the
/// merges are the same at every pass. The footprint is read around each
/// rewrite with the store synced, settled, compacted (`Engine::compact`) and
/// scanned by one entry: supdb keeps the tables its landings replaced until
/// the writer's upkeep looks at them, which it does for a scan. It is the
/// bytes of its files on disk, with the files it removed and still holds open
/// or mapped (`held_deleted_bytes`, `held_still`) and less what it may write again
/// (`Engine::reusable_bytes`), and the process's anonymous bytes after the
/// allocator's free pages are given back. The cell is what the held rewrite
/// grew the footprint by less what the last control did, per byte stored. An
/// engine fills what it keeps to write into again before its files stop
/// growing, so two growths alike are a control only where no more are made. A
/// quantity whose last two controls differ, or which reads under nothing, has
/// no value and is named. The snapshot is dropped before the pass goes on. None
/// for an arm with no snapshot to hold, and nothing rewritten for it.
#[allow(clippy::too_many_arguments)]
fn snapshot_hold(
    e: &mut dyn Engine,
    arm: &str,
    dir: &Path,
    size: u64,
    km: &KeyMap,
    plan: &Plan,
    payload: &Payload,
) -> Result<Option<SnapshotHeld>, String> {
    let look = &mut || held_deleted_bytes(dir);
    snapshot_hold_by(e, arm, look, size, km, plan, payload)
}

/// `snapshot_hold` with the count of the files removed and held given.
#[allow(clippy::too_many_arguments)]
fn snapshot_hold_by(
    e: &mut dyn Engine,
    arm: &str,
    look: &mut dyn FnMut() -> u64,
    size: u64,
    km: &KeyMap,
    plan: &Plan,
    payload: &Payload,
) -> Result<Option<SnapshotHeld>, String> {
    by_width!(
        plan.keys.key_len(),
        snapshot_hold_w::<N>(e, arm, look, size, km, plan, payload)
    )
}

/// `snapshot_hold` at the keys' width, chosen once.
#[allow(clippy::too_many_arguments)]
fn snapshot_hold_w<const N: usize>(
    e: &mut dyn Engine,
    arm: &str,
    look: &mut dyn FnMut() -> u64,
    size: u64,
    km: &KeyMap,
    plan: &Plan,
    payload: &Payload,
) -> Result<Option<SnapshotHeld>, String> {
    // Asked first, so that an arm with none rewrites nothing.
    match e.hold_snapshot()? {
        Some(hold) => drop(hold),
        None => return Ok(None),
    }
    let mut giving_back = false;
    let mut settled = |e: &mut dyn Engine| -> Result<[i64; 2], String> {
        e.sync()?;
        e.settle()?;
        e.compact()?;
        let mut first = [0u8; N];
        km.key_into(0, &mut first);
        e.range(&first, 1)?;
        e.settle()?;
        let held = held_still(look);
        giving_back |= held.is_none();
        release_freed_memory();
        let disk = (e.size_bytes() + held.unwrap_or(0)) as i64 - e.reusable_bytes()? as i64;
        Ok([disk, anon_resident_bytes().unwrap_or(0) as i64])
    };
    let mut vrng = Rng::new(0x5A9);
    let mut rewrite = |e: &mut dyn Engine| -> Result<(), String> {
        let mut kb = [0u8; N];
        let mut buf = Batch::with_capacity(plan.batch, payload.value_size());
        for i in 0..size {
            km.key_into(i, &mut kb);
            buf.push(&kb, payload.get(&mut vrng));
            if buf.len() == plan.batch {
                buf.flush_updates(e)?;
                if e.background().iter().any(|(_, running)| *running > 0) {
                    e.settle()?;
                }
            }
        }
        if !buf.is_empty() {
            buf.flush_updates(e)?;
        }
        Ok(())
    };
    let stored = size as f64 * (N + plan.value_size) as f64;
    let mut at = vec![settled(e)?];
    let grew = |at: &[[i64; 2]], n: usize, i: usize| (at[n][i] - at[n - 1][i]) as f64 / stored;
    let slack = [HOLD_SLACK, HOLD_SLACK_MEMORY];
    // The files' last two growths both nothing.
    let level = |at: &[[i64; 2]]| {
        let n = at.len() - 1;
        n >= 2
            && [n - 1, n]
                .iter()
                .all(|&n| grew(at, n, 0).abs() <= HOLD_SLACK)
    };
    while at.len() <= HOLD_CONTROLS && !level(&at) {
        rewrite(e)?;
        at.push(settled(e)?);
    }
    // Whether the last two controls grew quantity `i` alike.
    let settled_at = [0, 1].map(|i| {
        let n = at.len() - 1;
        (grew(&at, n, i) - grew(&at, n - 1, i)).abs() <= slack[i]
    });
    let hold = e
        .hold_snapshot()?
        .ok_or("a snapshot the arm held a moment ago")?;
    rewrite(e)?;
    at.push(settled(e)?);
    drop(hold);
    let kept = |i: usize| -> Kept {
        let n = at.len() - 1;
        let kept = grew(&at, n, i) - grew(&at, n - 1, i);
        match (settled_at[i], kept >= -slack[i]) {
            (false, _) => Kept::Apart,
            (true, false) => Kept::UnderNothing,
            (true, true) => Kept::Bytes(kept.max(0.0)),
        }
    };
    let held = SnapshotHeld {
        disk: if giving_back {
            Kept::GivingBack
        } else {
            kept(0)
        },
        memory: kept(1),
    };
    let line = |i: usize, kept: Kept| {
        let at: Vec<String> = at.iter().map(|f| f[i].to_string()).collect();
        let kept = match kept {
            Kept::Bytes(x) => format!("{x:.3} bytes a byte stored"),
            left => format!("left out, {}", left.why_not().unwrap_or_default()),
        };
        format!("{} ({kept})", at.join(" -> "))
    };
    eprintln!(
        "snapshothold {arm} {size}: disk {}; anon {}",
        line(0, held.disk),
        line(1, held.memory)
    );
    Ok(Some(held))
}

/// The bytes of files under `dir` this process has removed and still holds,
/// open or mapped: what a store keeps of the files a rewrite replaced while
/// a reader may still read them, which the directory's listing no longer
/// shows. Each file once, by its inode: an open file by its allocation, a
/// file mapped and no longer open by the furthest byte a mapping of it
/// reaches. Zero off Linux, where there is no `/proc` to read it from.
fn held_deleted_bytes(dir: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(dir) = dir.canonicalize() else {
        return 0;
    };
    let prefix = dir.to_string_lossy().into_owned();
    let under =
        |target: &str| -> bool { target.starts_with(&prefix) && target.ends_with(" (deleted)") };
    let mut by_inode: BTreeMap<u64, u64> = BTreeMap::new();
    if let Ok(fds) = std::fs::read_dir("/proc/self/fd") {
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            if !under(&target.to_string_lossy()) {
                continue;
            }
            if let Ok(m) = std::fs::metadata(fd.path()) {
                let held = by_inode.entry(m.ino()).or_insert(0);
                *held = (*held).max(m.blocks() * 512);
            }
        }
    }
    if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
        for line in maps.lines() {
            // start-end perms offset dev inode path
            let mut f = line.splitn(6, char::is_whitespace);
            let (Some(range), Some(_), Some(off), Some(_), Some(ino), Some(path)) =
                (f.next(), f.next(), f.next(), f.next(), f.next(), f.next())
            else {
                continue;
            };
            if !under(path.trim_start()) {
                continue;
            }
            let (Some((a, b)), Ok(off), Ok(ino)) = (
                range.split_once('-'),
                u64::from_str_radix(off, 16),
                ino.parse::<u64>(),
            ) else {
                continue;
            };
            let (Ok(a), Ok(b)) = (u64::from_str_radix(a, 16), u64::from_str_radix(b, 16)) else {
                continue;
            };
            let held = by_inode.entry(ino).or_insert(0);
            *held = (*held).max(off + (b - a));
        }
    }
    by_inode.values().sum()
}

/// An engine's stalls by condition as the row keeps them, `stalls_` before
/// each (`Engine::stall_counts`).
fn stalls_of(e: &dyn Engine) -> Vec<(String, u64)> {
    e.stall_counts()
        .into_iter()
        .map(|(n, x)| (format!("stalls_{n}"), x))
        .collect()
}

/// An engine's named counts as the row keeps them.
fn owned(v: Vec<(&'static str, u64)>) -> Vec<(String, u64)> {
    v.into_iter().map(|(n, x)| (n.to_string(), x)).collect()
}

/// The sizing a pass of `plan` opens its store of `size` keys of `value`
/// bytes under: every open of the pass's, the crashed writer's among them.
pub(crate) fn pass_sizing(plan: &Plan, size: u64, map_gb: usize, value: u64) -> engines::Sizing {
    engines::Sizing {
        map_gb,
        keys: size,
        bound: plan.bound_bytes(),
        value,
        batch: plan.batch as u64,
        key: plan.keys.key_len() as u64,
        prefix: 0,
        log_whole: false,
    }
}

/// The sizing of the `threads` store: a pass's own, with FASTER's log whole
/// from the open, since that store's load is not timed and the first touches
/// of supdb's table are taken outside the clock too.
fn threads_sizing(plan: &Plan, size: u64, map_gb: usize) -> engines::Sizing {
    engines::Sizing {
        log_whole: true,
        ..pass_sizing(plan, size, map_gb, plan.value_size as u64)
    }
}

/// Which of a recovery's cold opens goes first: the next recovery's order
/// starts one on.
static COLD_ORDER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The store at `dir` opened cold (`ColdOpen`): every file under it synced
/// and dropped from the page cache, the drop held to `mincore`'s count of
/// what stayed and asked again where it fell short, then the open timed
/// with the process's device reads around it, and the store dropped. The
/// open is the arm's own under the pass's sizing
/// (`engines::reopen_sized_with`), with the check of the
/// key sections `check` where one is named. Its read of `key` answers
/// `want` bytes, as the recovered store's did, or the pass fails. None off
/// Linux, where nothing is dropped.
fn cold_open(
    arm: &str,
    dir: &Path,
    sizing: &engines::Sizing,
    check: Option<supdb::KeyCheck>,
    key: &[u8],
    want: usize,
) -> Result<Option<ColdOpen>, String> {
    if !cfg!(target_os = "linux") {
        return Ok(None);
    }
    let copy = cold_copy(dir)?;
    let dir = copy.as_path();
    drop_from_cache(dir)?;
    let io0 = IoCounters::read_now();
    let t = Instant::now();
    let mut e = engines::reopen_sized_with(arm, dir, sizing, check)?;
    let ms = t.elapsed().as_secs_f64() * 1e3;
    let read_bytes = IoCounters::read_now().since(&io0).read_bytes;
    let t = Instant::now();
    let got = e.get(key)?;
    let first_read_us = t.elapsed().as_secs_f64() * 1e6;
    if got != want {
        return Err(format!(
            "{arm} at {}: the cold open (check {check:?}) read {got} bytes for the last key \
             committed, where the recovered store read {want}",
            dir.display(),
        ));
    }
    drop(e);
    release_freed_memory();
    let _ = std::fs::remove_dir_all(dir);
    Ok(Some(ColdOpen {
        ms,
        read_bytes,
        first_read_us: Some(first_read_us),
    }))
}

/// A copy of the store at `dir`, every file read and written anew beside
/// it, for one cold open (`cold_open`): the store the recovery left stays
/// as it is for the next. Not a link: an open appends to its log and a
/// store in one file writes its data file in place.
#[cfg(target_os = "linux")]
fn cold_copy(dir: &Path) -> Result<PathBuf, String> {
    let mut name = dir.as_os_str().to_owned();
    name.push(".cold");
    let to = PathBuf::from(name);
    let _ = std::fs::remove_dir_all(&to);
    std::fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
    let mut files = Vec::new();
    collect_files(dir, &mut files);
    for from in files {
        let rel = from.strip_prefix(dir).map_err(|e| e.to_string())?;
        let at = to.join(rel);
        if let Some(parent) = at.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        copy_sparse(&from, &at)
            .map_err(|e| format!("{} to {}: {e}", from.display(), at.display()))?;
    }
    Ok(to)
}

/// `from` copied to `at`, its holes left holes. A store LMDB writes
/// through its map is a file as long as the map and all but its pages a
/// hole: with the hole written out, the copy is gigabytes of zeros on the
/// device ahead of the open it is made for, and not the store it is of.
#[cfg(target_os = "linux")]
fn copy_sparse(from: &Path, at: &Path) -> std::io::Result<()> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut src = std::fs::File::open(from)?;
    let mut dst = std::fs::File::create(at)?;
    let len = src.metadata()?.len();
    dst.set_len(len)?;
    // SAFETY: a seek of a file this function holds open, which reads and
    // writes no memory of ours.
    let seek = |f: &std::fs::File, to: u64, what: libc::c_int| match unsafe {
        libc::lseek(f.as_raw_fd(), to as libc::off_t, what)
    } {
        n if n >= 0 => Ok(Some(n as u64)),
        _ => match std::io::Error::last_os_error() {
            // Nothing but a hole from `to` to the file's end.
            e if e.raw_os_error() == Some(libc::ENXIO) => Ok(None),
            e => Err(e),
        },
    };
    let mut done = 0;
    while let Some(data) = seek(&src, done, libc::SEEK_DATA)? {
        done = seek(&src, data, libc::SEEK_HOLE)?.unwrap_or(len);
        src.seek(SeekFrom::Start(data))?;
        dst.seek(SeekFrom::Start(data))?;
        std::io::copy(&mut (&src).take(done - data), &mut dst)?;
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn cold_copy(dir: &Path) -> Result<PathBuf, String> {
    Err(format!("{}: no cold open off Linux", dir.display()))
}

/// Every file under `dir` synced and dropped from the page cache
/// (`POSIX_FADV_DONTNEED`), then held to `mincore`: a file with a page
/// still resident is synced and dropped again, three times at most, and a
/// page that outlives the third is an error naming its file, since an
/// open timed over it is not cold.
#[cfg(target_os = "linux")]
fn drop_from_cache(dir: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    collect_files(dir, &mut files);
    for path in files {
        let mut left = 0;
        for _ in 0..3 {
            let Ok(f) = std::fs::File::open(&path) else {
                break;
            };
            let _ = f.sync_all();
            // SAFETY: advice over the whole of a file this process holds
            // open; it reads and writes no memory of ours.
            unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
            left = resident_pages(&f);
            if left == 0 {
                break;
            }
        }
        if left > 0 {
            return Err(format!(
                "{}: {left} pages stayed in the page cache past three drops, so its open \
                 would not be cold",
                path.display()
            ));
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn drop_from_cache(_dir: &Path) -> Result<(), String> {
    Ok(())
}

/// The regular files under `dir`, its subdirectories' included.
#[cfg(target_os = "linux")]
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let path = ent.path();
        match ent.file_type() {
            Ok(t) if t.is_dir() => collect_files(&path, out),
            Ok(t) if t.is_file() => out.push(path),
            _ => {}
        }
    }
}

/// The pages of `f` the page cache holds, by `mincore` over a mapping made
/// here and given back; a file that cannot be mapped reads as none.
#[cfg(target_os = "linux")]
fn resident_pages(f: &std::fs::File) -> u64 {
    let len = f.metadata().map(|m| m.len() as usize).unwrap_or(0);
    if len == 0 {
        return 0;
    }
    let page = 4096usize;
    // SAFETY: a shared read-only mapping of a file this process holds
    // open, checked for failure, never read, and unmapped here; `vec` has
    // a byte for each page of it.
    unsafe {
        let p = libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            f.as_raw_fd(),
            0,
        );
        if p == libc::MAP_FAILED {
            return 0;
        }
        let mut vec = vec![0u8; len.div_ceil(page)];
        let n = if libc::mincore(p, len, vec.as_mut_ptr().cast()) == 0 {
            vec.iter().filter(|v| *v & 1 != 0).count() as u64
        } else {
            0
        };
        libc::munmap(p, len);
        n
    }
}

/// `recover_store_w` at the keys' width, chosen once.
fn recover_store(
    arm: &str,
    dir: &Path,
    size: u64,
    map_gb: usize,
    plan: &Plan,
    shuffled: bool,
) -> Result<Recovered, String> {
    by_width!(
        plan.keys.key_len(),
        recover_store_w::<N>(arm, dir, size, map_gb, plan, shuffled)
    )
}

/// Whether the lag sweep scans `arm`'s store at the point that has written
/// `pct` in a hundred of its keys: at every one, and for an arm of FASTER's
/// promise at the last alone. FASTER has no ordered scan, so its bursts
/// follow one another, and the arm read beside it meets its bursts as FASTER
/// does: scans between them would leave it work that is a scan's and no
/// write's.
fn scanned_at(arm: &str, pct: u64) -> bool {
    engines::guarantee(arm) != Some(Guarantee::Memory) || pct == LAG_PCT[LAG_PCT.len() - 1]
}

/// The lag sweep, on the store the shuffled load just left, so it
/// costs no load of its own: the same scans as the scan workload, at
/// each depth of unmerged writes. The first point is the drained
/// store; each point after it writes another slice of the store, keys no
/// point before it wrote (`LAG_PCT`), and scans with no `sync` between, so
/// the curve is scan throughput against merge lag rather than one number at whatever lag a
/// workload happened to leave. An arm that stands with FASTER scans behind
/// its last burst alone (`scanned_at`). The bursts are never divided: a store is
/// updated by its slice whole or the point is another store's. Each
/// point's scans are counted around under `scan-lag` and its burst
/// under `lag-burst`, both with the point's suffix.
#[allow(clippy::too_many_arguments)]
fn lag_sweep_w<const N: usize>(
    e: &mut dyn Engine,
    arm: &str,
    dir: &Path,
    size: u64,
    scans: u64,
    scan_keys: u64,
    plan: &Plan,
    payload: &Payload,
    counting: &mut Counting<'_>,
    scan_lag: &mut Vec<(u64, f64)>,
    burst_lag: &mut Vec<(u64, f64)>,
    rewarm_bursts: bool,
    writes: &mut Wrote,
) -> Result<u32, String> {
    let mut rewarms = 0u32;
    let mut kb = [0u8; N];
    let km = plan.keymap(size);
    let mut vrng = Rng::new(0x1A5);
    let mut updated = 0u64;
    let order = Permutation::new(size, LAG_ORDER_SEED);
    let mut buf = Batch::with_capacity(plan.batch, payload.value_size());
    for pct in LAG_PCT {
        let want = size * pct / 100;
        let suffix = lag_suffix(pct);
        // The burst is timed as well as the scans after it: an engine can
        // make its scans fast by converting the burst's writes while it
        // takes them, and a point that times only the scans would credit
        // the conversion without charging for it.
        let wrote = want.saturating_sub(updated);
        // With `SUPDB_LAG_COUNTERS` set, the store's counters around each
        // point, read before its burst and after its pass and never
        // between, since a counter read takes the writer's upkeep home.
        // The deltas go to stderr as `lagcounters`, one line a point: the
        // scans' phases before their walk, the threads' time, the blocks
        // built and the forms copied, which say what a pass was made of
        // in the suite's own shape rather than a probe's.
        let counting_store = std::env::var_os("SUPDB_LAG_COUNTERS").is_some();
        let c0 = if counting_store {
            e.counters()
        } else {
            Vec::new()
        };
        let (flt_up0, flt_main0) = if counting_store {
            (minflt_of("supdb-upkeep"), minflt_self())
        } else {
            (0, 0)
        };
        // The long-lived threads' major faults, read before the burst, at
        // its end and after the pass (`lagmajflt`): whose reads of the
        // store's files went to the device, in the burst and in the pass
        // apart, where `lagdev` has the group's whole count over the pass.
        let mf0 = if counting_store { lag_majflt() } else { [0; 3] };
        // A burst follows the scans of the point before, or the burst
        // before where no scan was made (`RewarmAt`).
        if rewarm_bursts && wrote > 0 {
            writes.hold(e, arm, size, "a burst", |k| key_of(&km, k))?;
            rewarms += rewarm(e, arm, size, &km, plan)?;
        }
        let cb = if wrote > 0 { counting.begin() } else { None };
        let (from, mut drawn) = (updated, vrng.clone());
        writes.owe(move |wrote| {
            let (order, draws) = (Permutation::new(size, LAG_ORDER_SEED), wrote.draws());
            for i in from..want {
                wrote.put((order.at(i), draws.next(&mut drawn)));
            }
        });
        let burst_cpu0 = thread_cpu_us();
        let tw = Instant::now();
        while updated < want {
            km.key_into(order.at(updated), &mut kb);
            buf.push_key(&kb, payload.get(&mut vrng));
            updated += 1;
            if buf.len() == plan.batch {
                buf.flush_updates(e)?;
            }
        }
        if !buf.is_empty() {
            buf.flush_updates(e)?;
        }
        let burst_secs = tw.elapsed().as_secs_f64();
        // The writer's own CPU over the burst, for the `lagburst` line: a
        // burst slower than its CPU was waiting or descheduled, one as slow
        // as its CPU was its own work.
        let burst_cpu_ms = thread_cpu_us().saturating_sub(burst_cpu0) as f64 / 1e3;
        // The burst is the point's share of the store, once, and is not
        // stretched to the minimum: a longer one would be another point
        // (`min_pass_governs`).
        if wrote > 0 {
            counting.end(cb, LAG_BURST, &suffix, None, wrote, burst_secs);
            burst_lag.push((pct, wrote as f64 / burst_secs));
        }
        // The process's anonymous bytes where the burst ends, before a scan
        // has shed or built anything: what a burst leaves in the forms'
        // memory is the point the pass after it cannot see, since the
        // `lagmem` line is read at the pass's end. Read from the kernel and
        // not from the engine, so it takes nothing back from the upkeep.
        // It does stand between the burst and the scans, which the suite
        // otherwise reads nothing between: a read of a `/proc` file, and
        // under `SUPDB_LAG_ARENAS` also the allocator's report by arena
        // (`malloc_info`), which walks every free chunk of every arena
        // under the arena's lock, milliseconds with tens of thousands of
        // chunks and the upkeep thread's allocations among the waits. That
        // lengthens the window the thread files the burst in, the same for
        // every arm; the rates of a run that counts are not read for it.
        if counting_store {
            eprintln!(
                "lagburst {arm} {pct} anon_mb {} burst_ms {:.1} burst_cpu_ms {burst_cpu_ms:.1}",
                anon_resident_bytes().map_or(0, |b| b >> 20),
                burst_secs * 1e3
            );
            if std::env::var_os("SUPDB_LAG_ARENAS").is_some() {
                lag_arenas("lagburstarenas", arm, &pct.to_string());
            }
        }
        let mf1 = if counting_store { lag_majflt() } else { [0; 3] };
        if pct == 0 {
            // The shuffled load's own tail is drained here and the merge
            // the drain hands to the segment work is joined, so no merge
            // runs into the points. This said "the fully merged store" and
            // called `sync` alone, which joins no merge: the merge ran
            // beside the first burst on the guest's four vCPUs, and the
            // buffered arm's one-percent burst read one rep in six at a
            // third of its rate -- a burst a hundredth of the store wide
            // against a paced share of a hundredth of the partitions'
            // keys, which the pieces still unmerged undercounted, so the
            // burst crossed the share at its last commits and held for a
            // pass the merge had made long. The pieces the
            // background leaves below its trigger still stand here, in
            // some reps and not others, and `lagcounters` counts them.
            e.sync()?;
            // A probe, under `SUPDB_LAG_SQUEEZE_MB`: that many megabytes of
            // the pass's group reclaimed here, between the drain and the
            // settle (`Bound::squeeze`). It makes on purpose the start a
            // sweep has in some sittings and not in others, a store whose
            // files the load's own pressure pushed out of the page cache,
            // so that what the settle and the passes after it do about it
            // is priced in every rep and not in the reps the host chose.
            if let (Some(mb), Some(b)) = (lag_squeeze_mb(), counting.bound) {
                match b.squeeze(mb << 20) {
                    Ok(got) => eprintln!("lagsqueeze {arm} asked_mb {mb} took_mb {}", got >> 20),
                    Err(err) => eprintln!("lagsqueeze {arm} asked_mb {mb} failed: {err}"),
                }
            }
            e.settle()?;
        }
        // A probe, under `SUPDB_LAG_TOUCH`: every page of the store's files
        // the page cache holds read once here, through mappings of the
        // harness's own, before the point's pass (`touch_resident`) -- at
        // the sweep's first point alone under `settle`, at every point
        // under `all`. A page read back from the device costs its first
        // reader a fault below the guest that no counter here shows; the
        // probe takes those out of the pass, which prices what an engine
        // that touched what it asked back would have left to gain. The pass
        // after it is the probe's, and its rates are not read.
        match std::env::var("SUPDB_LAG_TOUCH").as_deref() {
            Ok("all") | Ok("settle") if pct == 0 => lag_touch(arm, pct, dir),
            Ok("all") => lag_touch(arm, pct, dir),
            _ => {}
        }
        // The burst is timed and kept where no scan follows it, and the
        // point has no scan cell.
        if !e.features().ordered_scan || !scanned_at(arm, pct) {
            continue;
        }
        // A probe, under `SUPDB_LAG_FORMS`: the block cache by partition
        // where the pass starts (`Engine::forms_by_partition`). It takes the
        // writer's upkeep home, which the pass after it would otherwise
        // wait out or race, so a run that prints it is a probe of where the
        // forms stand and its rates are not read.
        let forms_probe = std::env::var_os("SUPDB_LAG_FORMS").is_some();
        // A probe, under `SUPDB_LAG_TRIM_BEFORE`: the allocator's free pages
        // returned between the burst and its pass, the anonymous bytes
        // printed before and after (`lagtrimbefore`). For the question
        // whether the free chunks a burst leaves are what its pass is short
        // of; the pass after it is the probe's, and its rates are not read.
        if std::env::var_os("SUPDB_LAG_TRIM_BEFORE").is_some() {
            let before = anon_resident_bytes().map_or(0, |b| b >> 20);
            release_freed_memory();
            let after = anon_resident_bytes().map_or(0, |b| b >> 20);
            eprintln!("lagtrimbefore {arm} {pct} anon_mb {before} -> {after}");
        }
        if forms_probe {
            for l in e.forms_by_partition() {
                eprintln!("lagforms {arm} {pct} start {l}");
            }
            eprintln!("lagdrops {arm} {pct} start {}", e.forms_drop_reasons());
        }
        let mut g3 = KeyGen::new(KeyDist::Uniform, scan_keys, 0x1A7);
        // With `SUPDB_SCAN_OPS` set, every scan of the point's pass is timed
        // on its own, as the scan pass's are, and a `lagops` line per point
        // gives the first scans, the median, the pass in tenths -- the mean
        // of each tenth's scans in the order they ran, which says whether a
        // slow pass is slow at its start or throughout -- and the scanning
        // thread's CPU and context switches over the pass beside its wall:
        // a pass slower than its CPU was descheduled or waiting, one as slow
        // as its CPU stalled. The clock reads are a cost the rows must not
        // carry.
        let per_op = std::env::var_os("SUPDB_SCAN_OPS").is_some();
        let mut op_us: Vec<f64> = Vec::with_capacity(if per_op { scans as usize } else { 0 });
        let min = plan.min_pass_secs;
        let (cpu0, sw0) = if per_op {
            (thread_cpu_us(), thread_switches())
        } else {
            (0, (0, 0))
        };
        let irq0 = if per_op { irq_counts() } else { [0; 2] };
        // With `SUPDB_LAG_COUNTERS`, the device's and the group's side of
        // the pass: sectors the device read and wrote while the scans ran,
        // the process's own read and write bytes, and the group's dirty and
        // writeback pages at the pass's end with its faults over it, as a
        // `lagdev` line -- what a pass that reads nothing itself and runs
        // at a tenth of its CPU is waiting on.
        let dev0 = if counting_store {
            counting.dev_stat.as_deref().and_then(dev_sectors)
        } else {
            None
        };
        let io0 = if counting_store { proc_io() } else { None };
        let grp0 = if counting_store {
            counting.bound.and_then(|b| b.stat().ok())
        } else {
            None
        };
        let mut bytes = 0u64;
        let cs = counting.begin();
        lag_mark(arm, pct, "start");
        let t = Instant::now();
        let made = stretch(t, scans, min, |_, more| {
            for _ in 0..more {
                km.key_into(g3.next(), &mut kb);
                if per_op {
                    let t0 = Instant::now();
                    bytes += e.range(&kb, plan.scan_len)? as u64;
                    op_us.push(t0.elapsed().as_secs_f64() * 1e6);
                } else {
                    bytes += e.range(&kb, plan.scan_len)? as u64;
                }
            }
            Ok(())
        })?;
        let secs = t.elapsed().as_secs_f64();
        lag_mark(arm, pct, "end");
        counting.end(cs, "scan-lag", &suffix, None, made, secs);
        let pass = format!("scan-lag{suffix}");
        answered(arm, size, &pass, bytes, made * scan_bytes(plan, size))?;
        scan_lag.push((pct, (made * plan.scan_len as u64) as f64 / secs));
        if counting_store {
            let mb = |sectors: u64| sectors as f64 * 512.0 / (1u64 << 20) as f64;
            let dev = match (dev0, counting.dev_stat.as_deref().and_then(dev_sectors)) {
                (Some((r0, w0)), Some((r1, w1))) => {
                    format!(
                        "dev_read_mb {:.1} dev_write_mb {:.1}",
                        mb(r1 - r0),
                        mb(w1 - w0)
                    )
                }
                _ => "dev n/a".to_string(),
            };
            let io = match (io0, proc_io()) {
                (Some((r0, w0)), Some((r1, w1))) => format!(
                    "proc_read_mb {:.1} proc_write_mb {:.1}",
                    (r1 - r0) as f64 / (1u64 << 20) as f64,
                    (w1 - w0) as f64 / (1u64 << 20) as f64
                ),
                _ => "proc n/a".to_string(),
            };
            let grp = match (grp0, counting.bound.and_then(|b| b.stat().ok())) {
                (Some(g0), Some(g1)) => format!(
                    "dirty_mb {:.1} writeback_mb {:.1} pgfault {} pgmajfault {} refaults {} cache_mb {:.0} rss_mb {:.0}",
                    g1.dirty as f64 / (1u64 << 20) as f64,
                    g1.writeback as f64 / (1u64 << 20) as f64,
                    g1.pgfault.saturating_sub(g0.pgfault),
                    g1.pgmajfault.saturating_sub(g0.pgmajfault),
                    g1.workingset_refault_file
                        .saturating_sub(g0.workingset_refault_file),
                    g1.cache as f64 / (1u64 << 20) as f64,
                    g1.rss as f64 / (1u64 << 20) as f64
                ),
                _ => "group n/a".to_string(),
            };
            eprintln!(
                "lagdev {arm} {pct} pass_ms {:.1} | {dev} | {io} | {grp}",
                secs * 1e3
            );
        }
        if per_op && !op_us.is_empty() {
            let cpu_ms = thread_cpu_us().saturating_sub(cpu0) as f64 / 1e3;
            let sw1 = thread_switches();
            let n = op_us.len();
            let tenths: Vec<String> = (0..10)
                .map(|i| {
                    let a = i * n / 10;
                    let b = ((i + 1) * n / 10).max(a + 1).min(n);
                    let sum: f64 = op_us[a..b].iter().sum();
                    format!("{:.0}", sum / (b - a) as f64)
                })
                .collect();
            let mut sorted = op_us.clone();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let head: Vec<String> = op_us.iter().take(4).map(|u| format!("{u:.0}")).collect();
            let irq1 = irq_counts();
            eprintln!(
                "lagops {arm} {pct} scans {n} first {} med {:.1} max {:.0} sum_ms {:.1} pass_ms {:.1} cpu_ms {cpu_ms:.1} vcsw {} nvcsw {} tlb {} cal {} tenths {}",
                head.join("/"),
                sorted[n / 2],
                sorted[n - 1],
                op_us.iter().sum::<f64>() / 1e3,
                secs * 1e3,
                sw1.0.saturating_sub(sw0.0),
                sw1.1.saturating_sub(sw0.1),
                irq1[0].saturating_sub(irq0[0]),
                irq1[1].saturating_sub(irq0[1]),
                tenths.join("/")
            );
        }
        // A probe, under `SUPDB_LAG_REPEAT`: the point's same scans made
        // again straight after its pass, the same keys in the same order,
        // every one timed (`lagrepeat`). A pass slow by what its scans were
        // the first to touch repeats fast; one slow by the walk it takes
        // repeats as slow. The scans count toward everything the store
        // counts, so the points after it are the probe's.
        if std::env::var_os("SUPDB_LAG_REPEAT").is_some() {
            let mut g4 = KeyGen::new(KeyDist::Uniform, scan_keys, 0x1A7);
            let mut us: Vec<f64> = Vec::with_capacity(made as usize);
            let cpu = thread_cpu_us();
            let t = Instant::now();
            for _ in 0..made {
                km.key_into(g4.next(), &mut kb);
                let t0 = Instant::now();
                e.range(&kb, plan.scan_len)?;
                us.push(t0.elapsed().as_secs_f64() * 1e6);
            }
            let again = t.elapsed().as_secs_f64();
            let cpu_ms = thread_cpu_us().saturating_sub(cpu) as f64 / 1e3;
            us.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            eprintln!(
                "lagrepeat {arm} {pct} first_pass_ms {:.1} repeat_ms {:.1} cpu_ms {cpu_ms:.1} med {:.1}",
                secs * 1e3,
                again * 1e3,
                us.get(us.len() / 2).copied().unwrap_or(0.0)
            );
        }
        if counting_store {
            let c1 = e.counters();
            counters_line(
                "lagcounters",
                arm,
                &pct.to_string(),
                (
                    minflt_of("supdb-upkeep").saturating_sub(flt_up0),
                    minflt_self().saturating_sub(flt_main0),
                ),
                (burst_secs * 1e3, secs * 1e3),
                &c0,
                &c1,
            );
            census_line("lagcensus", arm, &pct.to_string(), e, true);
            let mf2 = lag_majflt();
            let d = |a: [u64; 3], b: [u64; 3], i: usize| b[i].saturating_sub(a[i]);
            eprintln!(
                "lagmajflt {arm} {pct} burst up {} maint {} main {} | pass up {} maint {} main {}",
                d(mf0, mf1, 0),
                d(mf0, mf1, 1),
                d(mf0, mf1, 2),
                d(mf1, mf2, 0),
                d(mf1, mf2, 1),
                d(mf1, mf2, 2),
            );
        }
        if forms_probe {
            for l in e.forms_by_partition() {
                eprintln!("lagforms {arm} {pct} end {l}");
            }
            eprintln!("lagdrops {arm} {pct} end {}", e.forms_drop_reasons());
        }
    }
    Ok(rewarms)
}

/// The seed of the order the lag sweep's bursts write the keys in.
const LAG_ORDER_SEED: u64 = 0x1A6;

/// `lag_sweep_w` at the keys' width, chosen once.
#[allow(clippy::too_many_arguments)]
fn lag_sweep(
    e: &mut dyn Engine,
    arm: &str,
    dir: &Path,
    size: u64,
    scans: u64,
    scan_keys: u64,
    plan: &Plan,
    payload: &Payload,
    counting: &mut Counting<'_>,
    scan_lag: &mut Vec<(u64, f64)>,
    burst_lag: &mut Vec<(u64, f64)>,
    rewarm_bursts: bool,
    writes: &mut Wrote,
) -> Result<u32, String> {
    by_width!(
        plan.keys.key_len(),
        lag_sweep_w::<N>(
            e,
            arm,
            dir,
            size,
            scans,
            scan_keys,
            plan,
            payload,
            counting,
            scan_lag,
            burst_lag,
            rewarm_bursts,
            writes
        )
    )
}

/// With `SUPDB_LAG_COUNTERS`, the lines after a point's `lagmem`: the
/// engine's census of what it holds (`Engine::memory_census`), the bytes
/// in megabytes and the counts as they are, beside the process's
/// anonymous bytes and the allocator's in use and free bytes taken again
/// at the same moment; and, with `detail`, the allocator's bytes by arena,
/// which says which thread's frees the free bytes are, and the anonymous
/// mappings by size. Read after `lagmem`, so the census's own allocations
/// are in neither. The mixes print the census line alone, one a mix
/// (`SUPDB_MIX_CENSUS`, the tag `mixcensus`), for what the process holds
/// by owner where a form file's fit beside it is the question.
fn census_line(tag: &str, arm: &str, point: &str, e: &dyn Engine, detail: bool) {
    let census = e.memory_census();
    if census.is_empty() {
        return;
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let mi = {
        // SAFETY: mallinfo2 reads the allocator's own totals.
        let mi = unsafe { libc::mallinfo2() };
        (mi.uordblks as u64, mi.fordblks as u64)
    };
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let mi = (0u64, 0u64);
    let mb = |b: u64| b as f64 / (1u64 << 20) as f64;
    let fields: Vec<String> = census
        .iter()
        .map(|(k, v)| {
            if k.ends_with("_n") {
                format!("{k} {v}")
            } else {
                format!("{k} {:.1}", mb(*v))
            }
        })
        .collect();
    let counters = e.counters();
    let counter = |name: &str| {
        counters
            .iter()
            .find(|(k, _)| *k == name)
            .map_or(0.0, |(_, v)| *v)
    };
    eprintln!(
        "{tag} {arm} {point} anon_mb {} inuse_mb {:.0} free_mb {:.0} mapped_mb {:.0} trims {:.0} looks {:.0} look_ms {:.1} | {}",
        anon_resident_bytes().map_or(0, |b| b >> 20),
        mb(mi.0),
        mb(mi.1),
        mb(supdb::Db::mapped_bytes() as u64),
        counter("forms_trims"),
        counter("forms_trim_looks"),
        counter("forms_trim_us") / 1e3,
        fields.join(" ")
    );
    if !detail {
        return;
    }
    lag_arenas("lagarenas", arm, point);
    // Whose the arenas' bytes were: every thread's peak, by its name and
    // whether it is still there (`alloc_census`), in the build that counts.
    #[cfg(feature = "alloc-census")]
    crate::alloc_census::report("mixthreads", arm, point);
    // The anonymous mappings of a megabyte and more, by size: what is
    // resident in each size class says which allocations they are (a
    // thread's heap, a memtable's arena block, a snapshot's, a slab's).
    let maps = anon_maps();
    if !maps.is_empty() {
        let total: u64 = maps.iter().map(|m| m.2).sum();
        let top: Vec<String> = maps
            .iter()
            .take(10)
            .map(|(size, count, rss)| format!("{:.1}mb x{count} rss {:.1}mb", mb(*size), mb(*rss)))
            .collect();
        eprintln!(
            "lagmaps {arm} {point} anon_rss_mb {:.0} | {}",
            mb(total),
            top.join(" | ")
        );
    }
    // The freed memory returned after every point, between its pass and
    // the next burst, where nothing is timed: a point's burst and pass are
    // measured on the memory they need and not on what the points before
    // left in the arenas, which at ten million keys under a bound of 1 GiB
    // was the difference between a sweep that ran and one the kernel
    // killed at the full rewrite. `SUPDB_LAG_TRIM` prints what the return
    // gave back.
    let probe = std::env::var_os("SUPDB_LAG_TRIM").is_some();
    let before = if probe {
        anon_resident_bytes().unwrap_or(0)
    } else {
        0
    };
    let t = Instant::now();
    release_freed_memory();
    if probe {
        let ms = t.elapsed().as_secs_f64() * 1e3;
        eprintln!(
            "lagtrim {arm} {point} anon_mb {} -> {} trim_ms {ms:.1}",
            before >> 20,
            anon_resident_bytes().unwrap_or(0) >> 20
        );
    }
}

/// The allocator's bytes by arena (`malloc_arenas`) as one line: the
/// bytes in use and free over the process, then each arena's bytes taken
/// from the system, its free bytes and the chunks they are in, and the
/// chunks mapped on their own. Read from the allocator and not from the
/// engine, so it takes nothing back from the upkeep; it still takes each
/// arena's lock to walk its free chunks, so where a burst ends it is
/// asked for (`SUPDB_LAG_ARENAS`) and not given.
pub(crate) fn lag_arenas(tag: &str, arm: &str, point: &str) {
    let mb = |b: u64| b as f64 / (1u64 << 20) as f64;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let mi = {
        // SAFETY: mallinfo2 reads the allocator's own totals.
        let mi = unsafe { libc::mallinfo2() };
        (mi.uordblks as u64, mi.fordblks as u64)
    };
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let mi = (0u64, 0u64);
    let (heaps, mmapped) = malloc_arenas();
    let arenas: Vec<String> = heaps
        .iter()
        .map(|(nr, system, free, chunks)| {
            format!(
                "a{nr} system_mb {:.1} free_mb {:.1} chunks {chunks}",
                mb(*system),
                mb(*free)
            )
        })
        .collect();
    if !arenas.is_empty() {
        eprintln!(
            "{tag} {arm} {point} inuse_mb {:.0} free_mb {:.0} | {} | mmapped chunks {} mb {:.1}",
            mb(mi.0),
            mb(mi.1),
            arenas.join(" | "),
            mmapped.0,
            mb(mmapped.1)
        );
    }
}

/// This process's anonymous mappings of at least a megabyte from
/// `/proc/self/smaps`, grouped by size to a tenth of a megabyte: the size,
/// how many, and their resident bytes, the most resident first.
fn anon_maps() -> Vec<(u64, u64, u64)> {
    let Ok(text) = std::fs::read_to_string("/proc/self/smaps") else {
        return Vec::new();
    };
    let mut groups: std::collections::BTreeMap<u64, (u64, u64)> = Default::default();
    let mut current: Option<(bool, u64, u64)> = None;
    let flush = |cur: &mut Option<(bool, u64, u64)>,
                 groups: &mut std::collections::BTreeMap<u64, (u64, u64)>| {
        if let Some((anon, size, rss)) = cur.take() {
            if anon && size >= 1 << 20 {
                // To 128 KB.
                let key = (size + (1 << 16)) >> 17 << 17;
                let g = groups.entry(key).or_default();
                g.0 += 1;
                g.1 += rss;
            }
        }
    };
    for line in text.lines() {
        let first = line.split_whitespace().next().unwrap_or("");
        if first.contains('-') && !first.ends_with(':') {
            flush(&mut current, &mut groups);
            let fields: Vec<&str> = line.split_whitespace().collect();
            let anon = fields.len() == 5 || fields.get(5) == Some(&"[heap]");
            current = Some((anon, 0, 0));
        } else if let Some(cur) = current.as_mut() {
            let kb = |l: &str| -> u64 {
                l.split_whitespace()
                    .nth(1)
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0)
                    * 1024
            };
            if line.starts_with("Size:") {
                cur.1 = kb(line);
            } else if line.starts_with("Rss:") {
                cur.2 = kb(line);
            }
        }
    }
    flush(&mut current, &mut groups);
    let mut out: Vec<(u64, u64, u64)> = groups
        .into_iter()
        .map(|(size, (count, rss))| (size, count, rss))
        .collect();
    out.sort_by_key(|m| std::cmp::Reverse(m.2));
    out
}

/// The heaps the allocator of this process has made, none where it does not
/// say (`malloc_arenas`).
fn malloc_heaps() -> Option<u64> {
    Some(malloc_arenas().0.len() as u64).filter(|n| *n > 0)
}

/// One arena as `malloc_info` reports it (its number, the bytes it has
/// taken from the system, the bytes free in it and the chunks those are
/// in) and, after the arenas, the chunks the allocator mapped on their own
/// (how many and their bytes).
type MallocArena = (u64, u64, u64, u64);
type MallocArenas = (Vec<MallocArena>, (u64, u64));

/// The allocator's arenas as `malloc_info` reports them: for each, its
/// number, the bytes it has taken from the system, the bytes it holds
/// free (the fast bins, the other bins and its top) and the free chunks
/// those are in. The main arena is 0 and a thread's frees go back to the
/// arena its allocation came from, which is how a thread that builds and
/// another that drops leave one arena's memory free and resident.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn malloc_arenas() -> MallocArenas {
    // SAFETY: a temporary file the allocator writes its report to and this
    // function reads back and closes; nothing else holds it.
    let text = unsafe {
        let f = libc::tmpfile();
        if f.is_null() {
            return (Vec::new(), (0, 0));
        }
        libc::malloc_info(0, f);
        let n = libc::ftell(f).max(0) as usize;
        libc::rewind(f);
        let mut buf = vec![0u8; n];
        let got = libc::fread(buf.as_mut_ptr().cast(), 1, n, f);
        libc::fclose(f);
        buf.truncate(got);
        String::from_utf8_lossy(&buf).into_owned()
    };
    // The attribute `name` of the first `<tag ...>` in `s` whose opening
    // starts with `open`, as a number.
    let attr = |s: &str, open: &str, name: &str| -> u64 {
        let Some(at) = s.find(open) else { return 0 };
        let rest = &s[at..];
        let rest = &rest[..rest.find("/>").unwrap_or(rest.len())];
        let key = format!("{name}=\"");
        rest.find(&key)
            .and_then(|i| {
                let v = &rest[i + key.len()..];
                v[..v.find('"')?].parse().ok()
            })
            .unwrap_or(0)
    };
    let mut out = Vec::new();
    for heap in text.split("<heap nr=\"").skip(1) {
        let heap = &heap[..heap.find("</heap>").unwrap_or(heap.len())];
        let nr: u64 = heap
            .split('"')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        let fast = attr(heap, "<total type=\"fast\"", "size");
        let rest = attr(heap, "<total type=\"rest\"", "size");
        let chunks = attr(heap, "<total type=\"fast\"", "count")
            + attr(heap, "<total type=\"rest\"", "count");
        let system = attr(heap, "<system type=\"current\"", "size");
        out.push((nr, system, fast + rest, chunks));
    }
    // After the last heap: the chunks the allocator mapped on their own.
    let tail = text.rfind("</heap>").map_or("", |i| &text[i..]);
    let mapped = (
        attr(tail, "<total type=\"mmap\"", "count"),
        attr(tail, "<total type=\"mmap\"", "size"),
    );
    (out, mapped)
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn malloc_arenas() -> MallocArenas {
    (Vec::new(), (0, 0))
}

/// Two arms in one process, alternating, paired rep by rep.
///
/// The row series answers whether a quantity moved between commits, and
/// is the wrong instrument for whether one option beats another: two of its
/// arms may stand a whole roster apart within a rep, and a median of five whole-pass throughputs carries about as
/// much spread as a fifteen percent option is worth. Both were measured.
/// A gate on the canonical forms read 1.156x and 1.186x for maintaining
/// regardless over two rows and 1.247x the other way over a third, per
/// rung 1.48, 1.48, 1.02, 0.66, and that comparison was never going to
/// resolve one row at a time.
///
/// So: one process, the two arms alternating, and the order swapped on
/// every other rep so neither stands first more often than the other.
/// Each rep is a pair over the same machine minute, and the difference
/// within a pair is what is reported -- a drift that lifts or drops both
/// cancels instead of landing on whichever arm met it. The sign test over
/// the pairs is the verdict; the ratio of medians is only its size.
pub fn ab(
    arms: (&str, &str),
    size: u64,
    reps: usize,
    plan: &Plan,
    log: &mut dyn std::io::Write,
) -> Result<(Vec<AbQuantity>, Vec<Kill>), String> {
    let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
    let map_gb = lmdb_map_gb(size, plan.keys.key_len() + plan.value_size);
    let root = std::env::temp_dir().join(format!("supdb-ab-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&root);
    let mut pairs: std::collections::BTreeMap<String, Vec<(f64, f64)>> = Default::default();
    let mut reps_of: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut killed: Vec<Kill> = Vec::new();
    let unbounded = memory::CacheGroup::default();
    let t0 = Instant::now();
    // Rep zero is the warmup, as it is for a row, and as for a row there
    // is none with each pass in a process of its own (`first_rep`).
    for rep in first_rep(plan)..=reps {
        // Alternate which arm goes first, so the cost of standing first
        // falls on each of them equally instead of on one of them always.
        // Which one is A is the order's, not the name's: an arm set
        // against itself is the control that says what a verdict looks
        // like when nothing differs, and by name it would always be A.
        let first_is_a = rep % 2 == 0;
        let order = if first_is_a {
            [arms.0, arms.1]
        } else {
            [arms.1, arms.0]
        };
        let mut got: Vec<(String, f64)> = Vec::new();
        for (i, arm) in order.iter().enumerate() {
            let dir = root.join(format!("{arm}-{rep}-{i}"));
            let outcome = if plan.fresh_process {
                pass_in_child(arm, &dir, size, rep, map_gb, plan)?
            } else {
                crate::duet::place_sink(arm, rep);
                PassOutcome::Done(Box::new(one_pass(
                    arm, &dir, size, map_gb, plan, &payload, None,
                )?))
            };
            let _ = std::fs::remove_dir_all(&dir);
            let outcome = with_memory(outcome, arm, &dir, size, rep, plan, &unbounded)?;
            let one = match outcome {
                PassOutcome::Done(one) => one,
                PassOutcome::Killed(k) => {
                    // The rep's pair is lost with either arm's pass, and
                    // the other arm is not run for a pair it cannot be in.
                    let _ = writeln!(
                        log,
                        "{:>6.0}s  rep {rep}/{reps}  {arm} KILLED under the bound{}; the rep's pair is lost",
                        t0.elapsed().as_secs_f64(),
                        k.after()
                    );
                    killed.push(k);
                    break;
                }
            };
            if let Some(k) = &one.memory_kill {
                let _ = writeln!(
                    log,
                    "rep {rep}/{reps}  {arm} its memory pass KILLED under the bound{}; its own stands",
                    k.after()
                );
                killed.push(k.clone());
            }
            if let Some(note) = audit_note(arm, size, rep, &one) {
                let _ = writeln!(log, "{note}");
            }
            let limit = plan.bound.as_ref().map(|b| b.limit());
            if let Some(note) = room_note(arm, size, rep, one.bound_room_above, limit) {
                let _ = writeln!(log, "{note}");
            }
            if i == 0 {
                got = reported(arm, one.flat());
            } else if rep > 0 {
                // Rep zero is the warmup, as it is for a row.
                for (name, second) in reported(arm, one.flat()) {
                    let Some((_, first)) = got.iter().find(|(n, _)| *n == name) else {
                        continue;
                    };
                    let (a, b) = if first_is_a {
                        (*first, second)
                    } else {
                        (second, *first)
                    };
                    reps_of.entry(name.clone()).or_default().push(rep);
                    pairs.entry(name).or_default().push((a, b));
                }
            }
        }
        let _ = writeln!(
            log,
            "{:>6.0}s  rep {rep}/{reps}{}",
            t0.elapsed().as_secs_f64(),
            if rep == 0 { " (warmup)" } else { "" }
        );
    }
    let _ = std::fs::remove_dir_all(&root);
    if pairs.is_empty() {
        return Err(format!(
            "no pair was measured: {} of {reps} reps were killed under the bound",
            killed.len()
        ));
    }
    // The sweep's decision quantity, per point and summed: the burst's
    // milliseconds plus `READ_WEIGHT` times the pass's, from the two
    // rates of each pair. A rate alone credits a change that moves work
    // from the pass into the burst, or the other way, without charging
    // for it; lower is better, as `p99_us` is.
    let entries = ((size / plan.scan_len as u64).max(1) * plan.scan_len as u64) as f64;
    let mut total: Vec<(f64, f64)> = Vec::new();
    // Every arm that scans does behind the last burst (`scanned_at`).
    let last = LAG_PCT[LAG_PCT.len() - 1];
    let swept = format!("scan-lag entries_per_s{}", lag_suffix(last));
    for w in LAG_PCT.windows(2) {
        let (prev, pct) = (w[0], w[1]);
        let e = pairs.get(&format!("scan-lag entries_per_s{}", lag_suffix(pct)));
        let u = pairs.get(&format!("scan-lag updates_per_s{}", lag_suffix(pct)));
        let (Some(e), Some(u)) = (e, u) else { continue };
        let wrote = (size * (pct - prev) / 100) as f64;
        let ms = |u: f64, e: f64| 1e3 * (wrote / u + READ_WEIGHT * entries / e);
        let j: Vec<(f64, f64)> = e
            .iter()
            .zip(u)
            .map(|(&(ea, eb), &(ua, ub))| (ms(ua, ea), ms(ub, eb)))
            .collect();
        if total.is_empty() {
            total = j.clone();
        } else {
            for (t, x) in total.iter_mut().zip(&j) {
                t.0 += x.0;
                t.1 += x.1;
            }
        }
        pairs.insert(format!("scan-lag weighted_ms{}", lag_suffix(pct)), j);
    }
    if !total.is_empty() {
        pairs.insert("scan-lag weighted_ms_updall".into(), total);
    }
    Ok((
        pairs
            .into_iter()
            .map(|(quantity, v)| {
                // The sweep's sums are of the reps its rates are of.
                let of = match quantity.starts_with("scan-lag weighted_ms") {
                    true => reps_of.get(&swept).cloned(),
                    false => reps_of.get(&quantity).cloned(),
                };
                AbQuantity::of(quantity, v, of.unwrap_or_default())
            })
            .collect(),
        killed,
    ))
}

/// One quantity's verdict over the pairs.
pub struct AbQuantity {
    pub quantity: String,
    pub a: f64,
    pub b: f64,
    /// Pairs where B was above A, and pairs that were not a tie.
    pub up: usize,
    pub n: usize,
    /// Two-sided sign test over those pairs.
    pub p: f64,
    /// The pairs themselves, (A, B), in rep order, and the rep of each.
    pub pairs: Vec<(f64, f64)>,
    pub reps: Vec<usize>,
}

impl AbQuantity {
    fn of(quantity: String, v: Vec<(f64, f64)>, reps: Vec<usize>) -> AbQuantity {
        let med = |x: Vec<f64>| crate::stats::Samples::new(x).median();
        let a = med(v.iter().map(|p| p.0).collect());
        let b = med(v.iter().map(|p| p.1).collect());
        let up = v.iter().filter(|(x, y)| y > x).count();
        let n = v.iter().filter(|(x, y)| y != x).count();
        AbQuantity {
            quantity,
            a,
            b,
            up,
            n,
            p: sign_p(up, n),
            pairs: v,
            reps,
        }
    }
}

/// Whether a quantity of a pairing's table says how a pass went and nothing
/// of how good an arm is: its operations, seconds and commits, the pool's
/// priming and the audit. It is printed and marked by nothing, and is no
/// member of the family a mark holds for (`holm`).
pub fn is_a_record(quantity: &str) -> bool {
    let (workload, q) = quantity.split_once(' ').unwrap_or(("", quantity));
    ["prime", AUDIT_WORKLOAD].contains(&workload) || is_ops(q) || is_secs(q) || q == "commits"
}

/// The pairs a family of `m` wants before any of it can be marked for the
/// whole table: the fewest whose sign test, every pair one way, is within
/// Holm's first bound.
pub fn pairs_wanted(m: usize) -> usize {
    (1..)
        .find(|n| sign_p(*n, *n) <= SIGN_ALPHA / m.max(1) as f64)
        .unwrap_or(1)
}

/// Which of `ps` hold at `alpha` for the family as a whole, by Holm's
/// step-down: the smallest against `alpha / m`, the next against
/// `alpha / (m - 1)`, and so on until one fails, which is valid however
/// the quantities depend on each other -- and a pass's quantities do.
pub fn holm(ps: &[f64], alpha: f64) -> Vec<bool> {
    let mut order: Vec<usize> = (0..ps.len()).collect();
    order.sort_by(|&i, &j| ps[i].total_cmp(&ps[j]));
    let m = ps.len();
    let mut held = vec![false; m];
    for (k, &i) in order.iter().enumerate() {
        if ps[i] > alpha / (m - k) as f64 {
            break;
        }
        held[i] = true;
    }
    held
}

/// The share of the quantities a pairing of `n` pairs marks where nothing
/// differs: how often a coin's split is under `SIGN_ALPHA`, which is less than
/// that at any count of pairs, since only so many splits there are.
pub fn coin_marks(n: usize) -> f64 {
    let once = |up: usize| -> f64 {
        let ways = (0..up).fold(1f64, |c, i| c * (n - i) as f64 / (i + 1) as f64);
        ways / 2f64.powi(n as i32)
    };
    (0..=n)
        .filter(|up| sign_p(*up, n) < SIGN_ALPHA)
        .map(once)
        .sum()
}

/// Two-sided sign test: the chance of a split at least this lopsided from
/// a coin. Exact, since the pair counts here are small.
fn sign_p(up: usize, n: usize) -> f64 {
    if n == 0 {
        return 1.0;
    }
    let hi = up.max(n - up);
    let mut tail = 0f64;
    for k in hi..=n {
        let mut c = 1f64;
        for i in 0..k {
            c = c * (n - i) as f64 / (i + 1) as f64;
        }
        tail += c;
    }
    (2.0 * tail / 2f64.powi(n as i32)).min(1.0)
}

/// What a reader thread does per operation.
#[derive(Clone, Copy)]
enum Op {
    Get,
    Range(usize),
    /// A get of a key that a store of `absent::load` does not hold.
    Absent,
}

/// The thread counts of the reads of absent keys: one, and the plan's; one
/// alone in a duet, whose sides share a CPU.
fn absent_threads(threads: &[usize], duet: bool) -> Vec<usize> {
    let more = threads.iter().copied().filter(|t| *t != 1 && !duet);
    std::iter::once(1).chain(more).collect()
}

/// The absent reads' draws are a stream of their own.
const READ_ABSENT_SEED: u64 = 0xAB5E;

/// Thread `i` of `threads`' share of `ops`: as even as `ops` divides,
/// the remainder one each to the first threads, so the shares sum to
/// `ops` and the work at every count is the single-threaded pass's.
fn share(ops: u64, threads: usize, i: usize) -> u64 {
    ops / threads as u64 + u64::from((i as u64) < ops % threads as u64)
}

/// Thread `i`'s seed under a pass's base seed. Distinct per thread and
/// deterministic: one multiplicative mix of the base and the thread's
/// index, so the streams do not start a few steps apart.
fn thread_seed(seed: u64, i: usize) -> u64 {
    (seed + i as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// `ops` operations of `op`, keys drawn uniformly below `keys`, split
/// across `threads` threads, each through a reader of its own -- made on
/// this thread, opened on its own -- and a generator seeded apart from
/// the others'. The threads are released together and each times itself
/// from its release to its finish, making its share and going on to the
/// minimum `min` from its own release (`stretch`); the result is the
/// aggregate, seconds from the first release to the last finish, so the
/// spawning and the opening are outside the clock, the operations every
/// thread made, and the bytes every thread read back, which the caller
/// holds to what the store holds, since a reader over a different store
/// would post a throughput like any other.
///
/// The clock is the threads' own and not this thread's. The first
/// version started it when this thread's `wait` returned, which on a
/// loaded box was tens of microseconds after the workers were running,
/// and a hundred scans on four threads at ten thousand keys were over by
/// then: the smoke run recorded them at billions of entries a second.
///
/// With `SUPDB_THREAD_SPANS` set, one `threadspans` line per pass on
/// stderr, for every arm: the span and how much of it is the threads'
/// release and finish skew, each thread's own wall and CPU time, and the
/// run and run-queue wait of every other thread of the process across
/// the pass. The span of a pass at the small rungs is under two
/// milliseconds where a thread hand-off here costs up to a fifth of one,
/// so a three-thread cell's spread is the skew's as much as the engine's,
/// and the line says which; the per-thread columns say whether a loss
/// against the comparator is every thread's rate, one thread's, or a
/// thread of the engine's on the fourth core. Off, the pass reads no
/// clock it did not; on, two thread-clock reads a thread a pass.
///
/// With `count`, each thread reads its own device bytes and major faults
/// at its release and at its finish, outside its clock, and the sum of
/// the deltas is `Threaded::own`: a bounded pass's counts are the
/// operating threads' (`Counting`), and the process's counters would
/// blend the readers' faults with the engine's merges beside them.
// Eight parameters: clippy::too_many_arguments, allowed as `lag_sweep` allows it.
#[allow(clippy::too_many_arguments)]
fn threaded_w<const N: usize>(
    e: &dyn Engine,
    pass: &str,
    threads: usize,
    ops: u64,
    keys: u64,
    km: &KeyMap,
    seed: u64,
    op: Op,
    count: bool,
    min: f64,
) -> Result<Threaded, String> {
    if threads == 0 {
        return Err("a threaded pass needs at least one thread".to_string());
    }
    let spans = std::env::var_os("SUPDB_THREAD_SPANS").is_some();
    let mut openers = Vec::with_capacity(threads);
    for _ in 0..threads {
        openers.push(e.thread_reader()?);
    }
    let barrier = std::sync::Barrier::new(threads + 1);
    type Timed = Result<(Instant, Instant, u64, u64, u64, (u64, u64)), String>;
    let mut sched_before = Vec::new();
    let results: Vec<Timed> = std::thread::scope(|s| {
        let workers: Vec<_> = openers
            .into_iter()
            .enumerate()
            .map(|(i, open)| {
                let barrier = &barrier;
                let share = share(ops, threads, i);
                let seed = thread_seed(seed, i);
                let work = move || -> Timed {
                    // Every thread reaches the barrier whatever opening
                    // did: one that returned before it would leave the
                    // others and the clock waiting forever, and a panic
                    // in an opener is caught for the same reason.
                    let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(open))
                        .unwrap_or_else(|_| Err("the reader's opener panicked".to_string()));
                    let mut g = KeyGen::new(KeyDist::Uniform, keys, seed);
                    let mut kb = [0u8; N];
                    barrier.wait();
                    // This thread's own counters at its release, read
                    // before its clock starts so the two `/proc` reads
                    // are outside it; a bounded pass only.
                    let (rb0, mf0) = if count {
                        (
                            thread_read_bytes().ok_or_else(|| THREAD_IO_MISSING.to_string())?,
                            majflt_self().ok_or_else(|| THREAD_STAT_MISSING.to_string())?,
                        )
                    } else {
                        (0, 0)
                    };
                    let start = Instant::now();
                    let cpu0 = if spans { thread_cpu_us() } else { 0 };
                    let mut r = opened?;
                    let mut bytes = 0u64;
                    let made = stretch(start, share, min, |_, more| {
                        for _ in 0..more {
                            let n = g.next();
                            bytes += match op {
                                Op::Get => {
                                    km.key_into(n, &mut kb);
                                    r.get(&kb)?
                                }
                                Op::Range(entries) => {
                                    km.key_into(n, &mut kb);
                                    r.range(&kb, entries)?
                                }
                                Op::Absent => {
                                    km.key_into(absent::gone(n), &mut kb);
                                    r.get(&kb)?
                                }
                            } as u64;
                        }
                        Ok(())
                    })?;
                    let end = Instant::now();
                    let cpu = if spans { thread_cpu_us() - cpu0 } else { 0 };
                    let own = if count {
                        (
                            thread_read_bytes()
                                .ok_or_else(|| THREAD_IO_MISSING.to_string())?
                                .saturating_sub(rb0),
                            majflt_self()
                                .ok_or_else(|| THREAD_STAT_MISSING.to_string())?
                                .saturating_sub(mf0),
                        )
                    } else {
                        (0, 0)
                    };
                    Ok((start, end, made, bytes, cpu, own))
                };
                // Named in the build that counts allocations by thread
                // (`alloc_census`), so a reader's are told from a seal's,
                // whose thread carries the process's name; unnamed
                // otherwise, as the readers have always been.
                #[cfg(feature = "alloc-census")]
                let worker = std::thread::Builder::new()
                    .name("bench-reader".into())
                    .spawn_scoped(s, work)
                    .expect("a reader thread");
                #[cfg(not(feature = "alloc-census"))]
                let worker = s.spawn(work);
                worker
            })
            .collect();
        // The other threads' clocks, read with the readers spawned and
        // not yet released; the readers report their own.
        if spans {
            sched_before = sched_of_tasks();
        }
        phase_mark(e.name(), &format!("{pass}-{threads}t"), "start");
        barrier.wait();
        workers
            .into_iter()
            .map(|w| {
                w.join()
                    .unwrap_or_else(|_| Err("a reader thread panicked".to_string()))
            })
            .collect()
    });
    phase_mark(e.name(), &format!("{pass}-{threads}t"), "end");
    let sched_after = if spans { sched_of_tasks() } else { Vec::new() };
    let mut timed = Vec::with_capacity(threads);
    let mut bytes = 0u64;
    let mut made = 0u64;
    let mut own = (0u64, 0u64);
    let mut first: Option<Instant> = None;
    let mut last: Option<Instant> = None;
    for r in results {
        let (start, end, n, b, cpu, o) = r?;
        made += n;
        bytes += b;
        own.0 += o.0;
        own.1 += o.1;
        first = Some(first.map_or(start, |f| f.min(start)));
        last = Some(last.map_or(end, |l| l.max(end)));
        timed.push((start, end, b, cpu));
    }
    let secs = match (first, last) {
        (Some(f), Some(l)) => l.duration_since(f).as_secs_f64(),
        _ => 0.0,
    };
    if let (true, Some(first), Some(last)) = (spans, first, last) {
        let us = |d: std::time::Duration| d.as_secs_f64() * 1e6;
        let last_start = timed.iter().map(|t| t.0).max().unwrap_or(first);
        let first_end = timed.iter().map(|t| t.1).min().unwrap_or(last);
        let mut line = format!(
            "threadspans {} {pass} {threads}t span_us={:.0} start_skew_us={:.0} end_skew_us={:.0}",
            e.name(),
            secs * 1e6,
            us(last_start.duration_since(first)),
            us(last.duration_since(first_end)),
        );
        for (i, (start, end, b, cpu)) in timed.iter().enumerate() {
            line += &format!(
                " | t{i} off_us={:.0} wall_us={:.0} cpu_us={cpu} bytes={b}",
                us(start.duration_since(first)),
                us(end.duration_since(*start)),
            );
        }
        // Every thread present at both readings that ran or waited at
        // all: the readers themselves have exited by the second reading
        // and are the columns above, and this thread's own run across the
        // pass is its wake from the barrier, the join and the second
        // reading's walk of /proc, which says nothing of the pass.
        // SAFETY: a plain syscall with no arguments.
        #[cfg(target_os = "linux")]
        let me = unsafe { libc::gettid() } as u32;
        // Off Linux there is no /proc/self/task, and both readings are empty.
        #[cfg(not(target_os = "linux"))]
        let me = 0u32;
        for (tid, comm, run1, wait1, slices1) in &sched_after {
            if *tid == me {
                continue;
            }
            let Some((_, _, run0, wait0, slices0)) = sched_before.iter().find(|t| t.0 == *tid)
            else {
                continue;
            };
            let (run, wait, slices) = (run1 - run0, wait1 - wait0, slices1 - slices0);
            if run == 0 && wait == 0 {
                continue;
            }
            line += &format!(
                " | {comm}/{tid} run_us={} wait_us={} slices={slices}",
                run / 1000,
                wait / 1000
            );
        }
        eprintln!("{line}");
    }
    Ok(Threaded {
        secs,
        ops: made,
        bytes,
        own,
    })
}

/// `threaded_w` at the keys' width, chosen once.
#[allow(clippy::too_many_arguments)]
fn threaded(
    e: &dyn Engine,
    pass: &str,
    threads: usize,
    ops: u64,
    keys: u64,
    km: &KeyMap,
    seed: u64,
    op: Op,
    count: bool,
    min: f64,
) -> Result<Threaded, String> {
    by_width!(
        km.width(),
        threaded_w::<N>(e, pass, threads, ops, keys, km, seed, op, count, min)
    )
}

/// What a threaded pass measured: the span from the first thread's release
/// to the last's finish, the operations every thread made, the bytes every
/// thread read back, and under a bound the threads' own (device bytes
/// read, major faults), summed.
struct Threaded {
    secs: f64,
    ops: u64,
    bytes: u64,
    own: (u64, u64),
}

/// What a threaded mix measured: the span from the first thread's release
/// to the last's finish, the operations every thread made, and the reads
/// among them with the bytes they handed back.
struct ThreadedMixed {
    secs: f64,
    ops: u64,
    reads: u64,
    bytes: u64,
    /// Each thread's operations, in the order of their seeds.
    each: Vec<u64>,
}

/// What a threaded mix's threads wrote, `each` its operations, drawn again
/// (`Wrote`) from the three draws `threaded_mix_in` gives each.
fn threads_writes(
    keys: u64,
    seed: u64,
    mix: ThreadedMix,
    dist: KeyDist,
    each: Vec<u64>,
    wrote: &mut Wrote,
) {
    let draws = wrote.draws();
    wrote.at_once(each.into_iter().enumerate().map(|(i, made)| {
        let seed = thread_seed(seed, i);
        let mut g = KeyGen::new(dist, keys, seed);
        let mut pick = Rng::new(seed ^ 0x5EED);
        let mut vrng = Rng::new(seed ^ 0xE2);
        (0..made).filter_map(move |_| -> Option<Write> {
            let k = g.next();
            let writes = match mix {
                ThreadedMix::HalfUpdates => pick.below(100) >= 50,
                ThreadedMix::Rmw => true,
            };
            writes.then(|| (k, draws.next(&mut vrng)))
        })
    }));
}

/// `ops` operations of `mix`, keys drawn by `dist` below `keys`, split
/// across `threads` threads that read and write the one store at once,
/// each through a handle of its own (`Engine::thread_writers`) -- made on
/// this thread, opened on its own -- with a key generator, a coin and a
/// value stream seeded apart from the others'. A thread's updates are
/// batched by `MIX_BATCH` and committed as the mixes commit theirs, its
/// tail inside its window; an engine with a read-modify-write of its own
/// runs it, one operation at a time (`ThreadWriter::rmw`), and what it
/// holds back is committed inside the window too (`ThreadWriter::finish`).
/// The clock is
/// `threaded`'s: the threads are released together and the result is the
/// span from the first release to the last finish.
///
/// Nothing syncs inside the window. A buffered arm's commit is in the
/// kernel when it returns, and what an engine promises less than that is
/// its arm's to say (`Features`).
///
/// With `SUPDB_THREADED_COUNTERS` set, each thread's handle's own counts
/// (`ThreadWriter::counters`), read once its share is done, summed over
/// the threads and printed as one `threadcounters` line a cell on stderr:
/// how a supdb handle's reads were answered, and under the shared table
/// the operations its own probe ended and the first touches it read
/// below it, which say which regime a cell is in.
///
/// Under the run's limit on a pass's length where `CUT` (`cut`), as
/// `mix_in` is: each thread reads the clock every `cut::CHECK_EVERY` of
/// its operations from its own release, and stops past the limit.
#[allow(clippy::too_many_arguments)]
fn threaded_mix_in<const N: usize, const CUT: bool>(
    e: &mut dyn Engine,
    pass: &str,
    threads: usize,
    ops: u64,
    keys: u64,
    km: &KeyMap,
    seed: u64,
    mix: ThreadedMix,
    dist: KeyDist,
    payload: &Payload,
    min: f64,
) -> Result<ThreadedMixed, String> {
    if threads == 0 {
        return Err("a threaded mix needs at least one thread".to_string());
    }
    let name = e.name();
    let counting = std::env::var_os("SUPDB_THREADED_COUNTERS").is_some();
    let openers = e.thread_writers(threads)?;
    let barrier = std::sync::Barrier::new(threads + 1);
    #[cfg(test)]
    let after = crate::cut::AFTER.get();
    type Counts = Vec<(&'static str, u64)>;
    type Timed = Result<(Instant, Instant, u64, bool, u64, u64, Counts), String>;
    let results: Vec<Timed> = std::thread::scope(|s| {
        let workers: Vec<_> = openers
            .into_iter()
            .enumerate()
            .map(|(i, open)| {
                let barrier = &barrier;
                let share = share(ops, threads, i);
                let seed = thread_seed(seed, i);
                s.spawn(move || -> Timed {
                    #[cfg(test)]
                    crate::cut::AFTER.set(after);
                    // Every thread reaches the barrier whatever opening
                    // did, as in `threaded`.
                    let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(open))
                        .unwrap_or_else(|_| Err("the writer's opener panicked".to_string()));
                    let mut g = KeyGen::new(dist, keys, seed);
                    let mut pick = Rng::new(seed ^ 0x5EED);
                    let mut vrng = Rng::new(seed ^ 0xE2);
                    let mut kb = [0u8; N];
                    let mut wbuf = Batch::with_capacity(MIX_BATCH, payload.value_size());
                    barrier.wait();
                    let start = Instant::now();
                    let before = counting.then(thread_usage);
                    let mut w = opened?;
                    let (mut reads, mut bytes) = (0u64, 0u64);
                    let deadline = crate::cut::Deadline::of(start, share);
                    let mut tick = crate::cut::CHECK_EVERY;
                    let mut cut_at: Option<u64> = None;
                    // Its share and on to the minimum from its own release
                    // (`stretch`): every key it draws was loaded, so the
                    // store's keys are the count's whatever the rate.
                    let made = stretch(start, share, min, |from, more| {
                        if CUT && cut_at.is_some() {
                            return Ok(());
                        }
                        for j in 0..more {
                            km.key_into(g.next(), &mut kb);
                            match mix {
                                ThreadedMix::HalfUpdates => {
                                    if pick.below(100) < 50 {
                                        bytes += w.get(&kb)? as u64;
                                        reads += 1;
                                    } else {
                                        wbuf.push_key(&kb, payload.get(&mut vrng));
                                    }
                                }
                                ThreadedMix::Rmw => {
                                    let v = payload.get(&mut vrng);
                                    reads += 1;
                                    match w.rmw(&kb, v) {
                                        Some(read) => bytes += read? as u64,
                                        None => {
                                            bytes += w.get(&kb)? as u64;
                                            wbuf.push_key(&kb, v);
                                        }
                                    }
                                }
                            }
                            if wbuf.len() >= MIX_BATCH {
                                wbuf.flush_updates_to(w.as_mut())?;
                            }
                            if CUT {
                                tick -= 1;
                                if tick == 0 {
                                    tick = crate::cut::CHECK_EVERY;
                                    let done = from + j + 1;
                                    if deadline.cuts(done) {
                                        cut_at = Some(done);
                                        return Ok(());
                                    }
                                }
                            }
                        }
                        Ok(())
                    })?;
                    let made = cut_at.unwrap_or(made);
                    wbuf.flush_updates_to(w.as_mut())?;
                    w.finish()?;
                    let end = Instant::now();
                    let mut counts = if counting { w.counters() } else { Vec::new() };
                    if let Some([user, sys, minflt, majflt]) = before {
                        // The thread's own clock and faults over its
                        // share, beside its wall: a thread slower than its
                        // CPU waited, and one whose kernel share grew with
                        // its faults paid for fresh pages.
                        let [u, s, mi, ma] = thread_usage();
                        counts.push(("wall_us", end.duration_since(start).as_micros() as u64));
                        counts.push(("user_us", u - user));
                        counts.push(("sys_us", s - sys));
                        counts.push(("minflt", mi - minflt));
                        counts.push(("majflt", ma - majflt));
                    }
                    Ok((start, end, made, cut_at.is_some(), reads, bytes, counts))
                })
            })
            .collect();
        phase_mark(name, &format!("{pass}-{threads}t"), "start");
        barrier.wait();
        workers
            .into_iter()
            .map(|w| {
                w.join()
                    .unwrap_or_else(|_| Err("a writer thread panicked".to_string()))
            })
            .collect()
    });
    phase_mark(name, &format!("{pass}-{threads}t"), "end");
    let (mut made, mut reads, mut bytes) = (0u64, 0u64, 0u64);
    let mut first: Option<Instant> = None;
    let mut last: Option<Instant> = None;
    // Summed over the threads.
    let mut counts: Vec<(&'static str, u64)> = Vec::new();
    let mut cut = false;
    let mut each = Vec::with_capacity(threads);
    for r in results {
        let (start, end, m, was_cut, n, b, c) = r?;
        made += m;
        each.push(m);
        cut |= was_cut;
        for (k, v) in c {
            match counts.iter_mut().find(|(n, _)| *n == k) {
                Some((_, t)) => *t += v,
                None => counts.push((k, v)),
            }
        }
        reads += n;
        bytes += b;
        first = Some(first.map_or(start, |f| f.min(start)));
        last = Some(last.map_or(end, |l| l.max(end)));
    }
    let secs = match (first, last) {
        (Some(f), Some(l)) => l.duration_since(f).as_secs_f64(),
        _ => 0.0,
    };
    if cut {
        let count = (0..threads).map(|i| share(ops, threads, i)).sum();
        crate::cut::record(name, &format!("{pass}_{threads}t"), keys, made, count, secs);
    }
    if counting {
        let mut line = format!("threadcounters {name} {pass} threads={threads} ops={made}");
        for (k, v) in &counts {
            line.push_str(&format!(" {k}={v}"));
        }
        eprintln!("{line}");
    }
    Ok(ThreadedMixed {
        secs,
        ops: made,
        reads,
        bytes,
        each,
    })
}

/// `threaded_mix_in` with no limit: the series' loop.
#[allow(clippy::too_many_arguments)]
fn threaded_mix_w<const N: usize>(
    e: &mut dyn Engine,
    pass: &str,
    threads: usize,
    ops: u64,
    keys: u64,
    km: &KeyMap,
    seed: u64,
    mix: ThreadedMix,
    dist: KeyDist,
    payload: &Payload,
    min: f64,
) -> Result<ThreadedMixed, String> {
    threaded_mix_in::<N, false>(
        e, pass, threads, ops, keys, km, seed, mix, dist, payload, min,
    )
}

/// `threaded_mix_in` under the run's limit (`cut`).
#[allow(clippy::too_many_arguments)]
fn threaded_mix_cut_w<const N: usize>(
    e: &mut dyn Engine,
    pass: &str,
    threads: usize,
    ops: u64,
    keys: u64,
    km: &KeyMap,
    seed: u64,
    mix: ThreadedMix,
    dist: KeyDist,
    payload: &Payload,
    min: f64,
) -> Result<ThreadedMixed, String> {
    threaded_mix_in::<N, true>(
        e, pass, threads, ops, keys, km, seed, mix, dist, payload, min,
    )
}

/// `threaded_mix_w` at the keys' width, chosen once.
#[allow(clippy::too_many_arguments)]
fn threaded_mix(
    e: &mut dyn Engine,
    pass: &str,
    threads: usize,
    ops: u64,
    keys: u64,
    km: &KeyMap,
    seed: u64,
    mix: ThreadedMix,
    dist: KeyDist,
    payload: &Payload,
    min: f64,
) -> Result<ThreadedMixed, String> {
    if crate::cut::on() {
        return by_width!(
            km.width(),
            threaded_mix_cut_w::<N>(e, pass, threads, ops, keys, km, seed, mix, dist, payload, min)
        );
    }
    by_width!(
        km.width(),
        threaded_mix_w::<N>(e, pass, threads, ops, keys, km, seed, mix, dist, payload, min)
    )
}

/// The calling thread's own user and system time, in microseconds, and
/// its minor and major faults (`getrusage(RUSAGE_THREAD)`), for the
/// threaded mixes' counters line.
#[cfg(target_os = "linux")]
fn thread_usage() -> [u64; 4] {
    // SAFETY: `getrusage` fills the struct it is handed and reads nothing.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: as above; the struct is this frame's own.
    unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut ru) };
    let us = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
    [
        us(ru.ru_utime),
        us(ru.ru_stime),
        ru.ru_minflt as u64,
        ru.ru_majflt as u64,
    ]
}

/// Nothing where the host has no per-thread usage.
#[cfg(not(target_os = "linux"))]
fn thread_usage() -> [u64; 4] {
    [0; 4]
}

/// With `SUPDB_MIX_KINDS` set, a mix's time by the kind of operation --
/// the reads, the scans and the commits -- summed over the mix and printed
/// as one `mixkinds` line a mix on stderr, for both arms alike, since the
/// clock reads around every operation are a cost the rows must not carry.
/// A mix's rate names none of its kinds; this names each. Beside them
/// the machine's TLB shootdowns and function-call interrupts over the mix
/// (`irq_counts`), which a store to a page a load mapped to the kernel's
/// zero page costs every busy CPU, and which no time by kind shows.
struct MixKinds {
    on: bool,
    gets: (u64, f64),
    scans: (u64, f64),
    commits: (u64, f64),
    /// The mix's first four scans and its longest, in seconds: a mix at
    /// the smallest rung is a millisecond, and a first scan that settles
    /// what the mix before left is a share of it no sum over the scans
    /// names.
    scan_first: [f64; 4],
    scan_max: f64,
    /// The same of its gets: the first, and the longest, in seconds, since
    /// the first operation of a mix is the first the writer makes after the
    /// pass before it, and pays for what that pass left.
    get_first: f64,
    get_max: f64,
    /// The same of its commits: the mix's first sync is the first the
    /// device takes after the passes before it, and its flush covers what
    /// they wrote and nobody synced.
    commit_first: f64,
    commit_max: f64,
    irq0: [u64; 2],
    /// The engine's seals and the milliseconds its commits spent freezing
    /// at the mix's start (`seals`, `freeze_ms`; zeros for an engine that
    /// counts neither), so the commits' time is read beside the freezes
    /// inside it.
    seals0: [f64; 2],
}

/// The engine's seals and freeze milliseconds as its counters have them.
fn seal_counts(e: &dyn Engine) -> [f64; 2] {
    let c = e.counters();
    let get = |k: &str| c.iter().find(|(n, _)| *n == k).map_or(0.0, |(_, v)| *v);
    [get("seals"), get("freeze_ms")]
}

impl MixKinds {
    fn new(e: &dyn Engine) -> MixKinds {
        let on = std::env::var_os("SUPDB_MIX_KINDS").is_some();
        MixKinds {
            on,
            gets: (0, 0.0),
            scans: (0, 0.0),
            commits: (0, 0.0),
            scan_first: [0.0; 4],
            scan_max: 0.0,
            get_first: 0.0,
            get_max: 0.0,
            commit_first: 0.0,
            commit_max: 0.0,
            irq0: if on { irq_counts() } else { [0; 2] },
            seals0: if on { seal_counts(e) } else { [0.0; 2] },
        }
    }

    fn start(&self) -> Option<Instant> {
        self.on.then(Instant::now)
    }

    /// A get's time, into the gets' sum and beside it the first and the
    /// longest.
    fn add_get(&mut self, t0: Option<Instant>) {
        if let Some(t0) = t0 {
            let d = t0.elapsed().as_secs_f64();
            if self.gets.0 == 0 {
                self.get_first = d;
            }
            self.get_max = self.get_max.max(d);
            self.gets.0 += 1;
            self.gets.1 += d;
        }
    }

    /// A commit's time, into the commits' sum and beside it the first and
    /// the longest.
    fn add_commit(&mut self, t0: Option<Instant>) {
        if let Some(t0) = t0 {
            let d = t0.elapsed().as_secs_f64();
            if self.commits.0 == 0 {
                self.commit_first = d;
            }
            self.commit_max = self.commit_max.max(d);
            self.commits.0 += 1;
            self.commits.1 += d;
        }
    }

    /// A scan's time, into the scans' sum and beside it the first four
    /// and the longest.
    fn add_scan(&mut self, t0: Option<Instant>) {
        if let Some(t0) = t0 {
            let d = t0.elapsed().as_secs_f64();
            if let Some(f) = self.scan_first.get_mut(self.scans.0 as usize) {
                *f = d;
            }
            self.scan_max = self.scan_max.max(d);
            self.scans.0 += 1;
            self.scans.1 += d;
        }
    }

    fn report(&self, e: &dyn Engine, arm: &str, mix: &str, size: u64, ops: u64, total: f64) {
        if self.on {
            let irq = irq_counts();
            let seals = seal_counts(e);
            eprintln!(
                "mixkinds {arm} {mix} size {size} ops {ops} gets {} {:.3} scans {} {:.3} first_us {:.1} {:.1} {:.1} {:.1} max_us {:.1} commits {} {:.3} total {:.3} tlb {} cal {} seals {} freeze {:.3} get_first_us {:.1} get_max_us {:.1} commit_first_us {:.1} commit_max_us {:.1}",
                self.gets.0,
                self.gets.1 * 1e3,
                self.scans.0,
                self.scans.1 * 1e3,
                self.scan_first[0] * 1e6,
                self.scan_first[1] * 1e6,
                self.scan_first[2] * 1e6,
                self.scan_first[3] * 1e6,
                self.scan_max * 1e6,
                self.commits.0,
                self.commits.1 * 1e3,
                total * 1e3,
                irq[0] - self.irq0[0],
                irq[1] - self.irq0[1],
                seals[0] - self.seals0[0],
                seals[1] - self.seals0[1],
                self.get_first * 1e6,
                self.get_max * 1e6,
                self.commit_first * 1e6,
                self.commit_max * 1e6
            );
        }
    }
}

/// One family of the six mixes, each in `MIX_ORDER` on the store the one
/// before leaves: the rate of each, with the counters, census, heat and
/// fold lines the environment asks for. `prefix` names the family's
/// workloads (`mix100`, `mix100s`) and `seed_salt` its key seeds, and
/// `inserted` carries the insert count across the families, since both
/// insert above the loaded keys.
#[allow(clippy::too_many_arguments)]
fn mix_family(
    e: &mut dyn Engine,
    arm: &str,
    prefix: &str,
    table: &[(char, u32, u32, u32, u32, u32, KeyDist); 6],
    seed_salt: u64,
    size: u64,
    km: &KeyMap,
    mix_ops: u64,
    min: f64,
    inserted: &mut u64,
    payload: &Payload,
    counting: &mut Counting,
    wrote: &mut Wrote,
) -> Result<Vec<(char, f64)>, String> {
    let mut ops_s = Vec::with_capacity(table.len());
    // With `SUPDB_MIX_COUNTERS` set, the store's counters around each mix,
    // as `SUPDB_LAG_COUNTERS` reads them around a lag point: one
    // `mixcounters` line a mix on stderr, read before the mix and after it
    // and never between. A mix's commits are inside its timed region, so
    // the line's burst is zero and its pass is the whole mix.
    let mix_counting = std::env::var_os("SUPDB_MIX_COUNTERS").is_some();
    // With `SUPDB_MIX_CENSUS` set, the engine's census of what the process
    // holds after each mix, one `mixcensus` line a mix, as the lag sweep's
    // `lagcensus`: the form files' fit beside the process is read there.
    // Set to `2`, the allocator's bytes by arena and the anonymous mappings
    // by size follow it, as they follow `lagcensus`: a walk of every free
    // chunk under each arena's lock, asked for and not given.
    let mix_census = std::env::var_os("SUPDB_MIX_CENSUS").is_some();
    let mix_census_detail = std::env::var("SUPDB_MIX_CENSUS").is_ok_and(|v| v == "2");
    let can_scan = e.features().ordered_scan;
    for letter in MIX_ORDER {
        let w = table.iter().find(|w| w.0 == letter).unwrap();
        if w.4 > 0 && !can_scan {
            continue;
        }
        let c0 = if mix_counting {
            e.counters()
        } else {
            Vec::new()
        };
        let (flt_up0, flt_main0) = if mix_counting {
            (minflt_of("supdb-upkeep"), minflt_self())
        } else {
            (0, 0)
        };
        let mix = format!("{prefix}-{letter}");
        // A probe's fold before the mixes it names (`SUPDB_MIX_FOLD`, the
        // letters, `Engine::fold`): the writes before the mix folded into
        // the store outside its window, its time and the form's cover on a
        // `mixfold` line. Never set for a row.
        if std::env::var("SUPDB_MIX_FOLD").is_ok_and(|v| v.contains(letter)) {
            let t = std::time::Instant::now();
            e.fold()?;
            eprintln!(
                "mixfold {arm} {mix} ms {:.0}",
                t.elapsed().as_secs_f64() * 1e3
            );
        }
        let before = *inserted;
        let cb = counting.begin();
        phase_mark(arm, &mix, "start");
        let (made, secs) = one_mix(
            e, arm, &mix, w, seed_salt, size, km, mix_ops, min, inserted, payload,
        )?;
        phase_mark(arm, &mix, "end");
        counting.end(cb, &mix, "", None, made, secs);
        let w = *w;
        wrote.owe(move |wrote| {
            let draws = wrote.draws();
            mix_writes(&w, seed_salt, size, mix_ops, made, before, draws, |write| {
                wrote.put(write)
            });
        });
        ops_s.push((letter, made as f64 / secs));
        if mix_counting {
            let c1 = e.counters();
            counters_line(
                "mixcounters",
                arm,
                &mix,
                (
                    minflt_of("supdb-upkeep").saturating_sub(flt_up0),
                    minflt_self().saturating_sub(flt_main0),
                ),
                (0.0, secs * 1e3),
                &c0,
                &c1,
            );
        }
        // With `SUPDB_MIX_HEAT` set, each form file's decodes over its life
        // after each mix, by partition (`Engine::zpage_heat`): a reader
        // differences consecutive mixes for where a mix's decodes land.
        if std::env::var_os("SUPDB_MIX_HEAT").is_some() {
            eprintln!("mixheat {arm} {mix} | {}", e.zpage_heat());
        }
        if mix_census {
            census_line("mixcensus", arm, &mix, &*e, mix_census_detail);
        }
    }
    Ok(ops_s)
}

/// What a mix of `ops` operations wrote in the `made` it made, drawn again
/// (`Wrote`), where the mixes before it had inserted `before` keys: the
/// draws of `mix_in`, but for the keys its reads draw once it has inserted.
#[allow(clippy::too_many_arguments)]
fn mix_writes(
    w: &(char, u32, u32, u32, u32, u32, KeyDist),
    seed_salt: u64,
    size: u64,
    ops: u64,
    made: u64,
    before: u64,
    draws: Draws,
    mut put: impl FnMut(Write),
) {
    let (letter, pread, pupd, pins, pscan, prmw, dist) = *w;
    let keyspace = match dist {
        KeyDist::Latest => size + before,
        KeyDist::Scrambled => size + before + 2 * (ops * pins as u64 / 100),
        _ => size,
    };
    let mut keys = KeyGen::new(dist, keyspace, 0x9C5B ^ letter as u64 ^ seed_salt);
    let mut pick = Rng::new(0x5EED ^ letter as u64);
    let mut vrng = Rng::new(0xE2);
    let (mut inserted, mut again) = (0u64, 0u64);
    // The keys there were as the mix began: of one that inserts only reads
    // are of drawn keys, so its commits move no write.
    assert!(
        pins == 0 || pupd + prmw == 0,
        "{letter} inserts and updates"
    );
    let mut existing = || loop {
        let k = keys.next();
        if k < size + before {
            return k;
        }
    };
    for i in 0..made {
        let roll = pick.below(100) as u32;
        let k = if roll < pread {
            existing();
            continue;
        } else if roll < pread + pupd {
            existing()
        } else if roll < pread + pupd + pins && i >= ops {
            again += 1;
            match inserted {
                0 => existing(),
                count => size + before + (again - 1) % count,
            }
        } else if roll < pread + pupd + pins {
            inserted += 1;
            size + before + inserted - 1
        } else if roll < pread + pupd + pins + pscan {
            existing();
            continue;
        } else if prmw > 0 {
            existing()
        } else {
            continue;
        };
        put((k, draws.next(&mut vrng)));
    }
}

/// What a mix's reads and scans handed back beside what the store holds for
/// them, summed as the mix runs and compared once its clock has stopped.
struct MixAnswers<const N: usize> {
    gets: u64,
    get_bytes: u64,
    scan_bytes: u64,
    /// The entries of the scans whose ends are known as they are asked.
    entries: u64,
    /// Of ids, whose inserts fall among the loaded keys: the least key with
    /// fewer than a scan's length of loaded keys from it on, and the scans
    /// from there up, each its start and the keys there were.
    top: Option<[u8; N]>,
    ended: Vec<([u8; N], u64)>,
}

impl<const N: usize> MixAnswers<N> {
    fn new(km: &KeyMap, size: u64) -> MixAnswers<N> {
        let top = (km.shape() == KeyShape::Ids).then(|| {
            let mut kb = [0u8; N];
            if size >= MIX_SCAN as u64 {
                km.key_into(size + 1 - MIX_SCAN as u64, &mut kb);
            }
            kb
        });
        MixAnswers {
            gets: 0,
            get_bytes: 0,
            scan_bytes: 0,
            entries: 0,
            top,
            ended: Vec::new(),
        }
    }

    /// A scan from the key of index `k`, of the `there` committed.
    #[inline]
    fn scanned(&mut self, k: u64, key: &[u8; N], there: u64) {
        match &self.top {
            // Numbered in key order: from `k` to the last committed.
            None => self.entries += (there - k).min(MIX_SCAN as u64),
            Some(top) if key < top => self.entries += MIX_SCAN as u64,
            Some(_) => self.ended.push((*key, there)),
        }
    }

    /// Refuses the mix where an answer was not the store's, which ends the
    /// mix with `there` keys of `value` bytes each.
    fn hold(
        &self,
        arm: &str,
        mix: &str,
        km: &KeyMap,
        size: u64,
        there: u64,
        value: usize,
    ) -> Result<(), String> {
        let value = value as u64;
        answered(
            arm,
            size,
            &format!("{mix}'s reads"),
            self.get_bytes,
            self.gets * value,
        )?;
        let mut entries = self.entries;
        if let (Some(top), false) = (&self.top, self.ended.is_empty()) {
            let mut kb = [0u8; N];
            let last: Vec<([u8; N], u64)> = (0..there)
                .filter_map(|n| {
                    km.key_into(n, &mut kb);
                    (kb >= *top).then_some((kb, n))
                })
                .collect();
            for (from, there) in &self.ended {
                let held = last.iter().filter(|(k, n)| k >= from && n < there).count();
                entries += held.min(MIX_SCAN) as u64;
            }
        }
        answered(
            arm,
            size,
            &format!("{mix}'s scans"),
            self.scan_bytes,
            entries * value,
        )
    }
}

/// One mix, its keys `N` bytes, under the run's limit on a pass's length
/// where `CUT` (`cut`): the clock read every `cut::CHECK_EVERY` operations
/// and the mix stopped past the limit, its cell the operations it made.
/// Without `CUT` the loop has no check at all, which is a row of the
/// series' loop.
#[allow(clippy::too_many_arguments)]
fn mix_in<const N: usize, const CUT: bool>(
    e: &mut dyn Engine,
    arm: &str,
    mix: &str,
    w: &(char, u32, u32, u32, u32, u32, KeyDist),
    seed_salt: u64,
    size: u64,
    km: &KeyMap,
    ops: u64,
    min: f64,
    inserted: &mut u64,
    payload: &Payload,
) -> Result<(u64, f64), String> {
    let (letter, pread, pupd, pins, pscan, prmw, dist) = *w;
    // The key space each distribution draws over. The latest distribution
    // is over every key that exists, the loaded ones and the ones the mixes
    // before this one committed, and grows as this mix's inserts commit.
    // YCSB's scrambled Zipfian folds onto a space fixed at the mix's start
    // -- the keys that exist plus twice the inserts expected, YCSB's own
    // fudge factor -- so which keys are popular does not move as keys are
    // inserted, and a draw above the last committed key is drawn again, as
    // YCSB draws it. The first family draws over the loaded keys, as every
    // row so far has.
    let keyspace = match dist {
        KeyDist::Latest => size + *inserted,
        KeyDist::Scrambled => size + *inserted + 2 * (ops * pins as u64 / 100),
        _ => size,
    };
    let mut keys = KeyGen::new(dist, keyspace, 0x9C5B ^ letter as u64 ^ seed_salt);
    // The inserts committed so far: every insert of the mixes before this
    // one, and this one's as its batches flush. A read never targets a key
    // whose commit has not returned.
    let mut committed = *inserted;
    let mut pick = Rng::new(0x5EED ^ letter as u64);
    let mut vrng = Rng::new(0xE2);
    let mut kb = [0u8; N];
    let mut wbuf = Batch::with_capacity(MIX_BATCH, payload.value_size());
    let mut wbuf_is_insert = false;
    let mut kinds = MixKinds::new(&*e);
    // A key that exists: a draw at or above the committed keys is drawn
    // again, which only the scrambled family's fixed space can produce.
    let existing = |keys: &mut KeyGen, committed: u64| loop {
        let k = keys.next();
        if k < size + committed {
            return k;
        }
    };
    // Past its count the mix goes on to the minimum with the same draws
    // (`stretch`), and an insert there writes again a key the count
    // inserted, the oldest first, so that the store every pass after it
    // meets holds the keys the count left, whatever the arm's rate: at ten
    // thousand keys a tenth of a second of D's inserts on the fastest arm
    // was five times the store. The count's own inserts are committed as
    // the count ends them, as the mix without its minimum did, so that a
    // batch never holds both.
    let first_insert = *inserted;
    let mut again = 0u64;
    let mut answers = MixAnswers::<N>::new(km, size);
    let t = Instant::now();
    let deadline = crate::cut::Deadline::of(t, ops);
    let mut tick = crate::cut::CHECK_EVERY;
    let mut cut_at: Option<u64> = None;
    let made = stretch(t, ops, min, |from, more| {
        if CUT && cut_at.is_some() {
            return Ok(());
        }
        for i in from..from + more {
            let past = i >= ops;
            if past && i == ops && wbuf_is_insert && !wbuf.is_empty() {
                let n = wbuf.len() as u64;
                let t0 = kinds.start();
                flush_mix(&mut wbuf, e, true)?;
                kinds.add_commit(t0);
                committed += n;
                if dist == KeyDist::Latest {
                    keys.set_keys(size + committed);
                }
            }
            let roll = pick.below(100) as u32;
            if roll < pread {
                km.key_into(existing(&mut keys, committed), &mut kb);
                let t0 = kinds.start();
                answers.get_bytes += e.get(&kb)? as u64;
                kinds.add_get(t0);
                answers.gets += 1;
            } else if roll < pread + pupd {
                km.key_into(existing(&mut keys, committed), &mut kb);
                wbuf.push_key(&kb, payload.get(&mut vrng));
                wbuf_is_insert = false;
            } else if roll < pread + pupd + pins && past {
                let count = *inserted - first_insert;
                let k = if count == 0 {
                    existing(&mut keys, committed)
                } else {
                    size + first_insert + again % count
                };
                again += 1;
                km.key_into(k, &mut kb);
                wbuf.push_key(&kb, payload.get(&mut vrng));
                wbuf_is_insert = false;
            } else if roll < pread + pupd + pins {
                km.key_into(size + *inserted, &mut kb);
                *inserted += 1;
                wbuf.push_key(&kb, payload.get(&mut vrng));
                wbuf_is_insert = true;
            } else if roll < pread + pupd + pins + pscan {
                let k = existing(&mut keys, committed);
                km.key_into(k, &mut kb);
                let t0 = kinds.start();
                answers.scan_bytes += e.range(&kb, MIX_SCAN)? as u64;
                kinds.add_scan(t0);
                answers.scanned(k, &kb, size + committed);
            } else if prmw > 0 {
                km.key_into(existing(&mut keys, committed), &mut kb);
                let t0 = kinds.start();
                answers.get_bytes += e.get(&kb)? as u64;
                kinds.add_get(t0);
                answers.gets += 1;
                wbuf.push_key(&kb, payload.get(&mut vrng));
                wbuf_is_insert = false;
            }
            if wbuf.len() >= MIX_BATCH {
                let n = wbuf.len() as u64;
                let t0 = kinds.start();
                flush_mix(&mut wbuf, e, wbuf_is_insert)?;
                kinds.add_commit(t0);
                if wbuf_is_insert {
                    committed += n;
                    if dist == KeyDist::Latest {
                        keys.set_keys(size + committed);
                    }
                }
            }
            if CUT {
                tick -= 1;
                if tick == 0 {
                    tick = crate::cut::CHECK_EVERY;
                    if deadline.cuts(i + 1) {
                        cut_at = Some(i + 1);
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    })?;
    let t0 = kinds.start();
    flush_mix(&mut wbuf, e, wbuf_is_insert)?;
    kinds.add_commit(t0);
    let total = t.elapsed().as_secs_f64();
    let made = cut_at.unwrap_or(made);
    kinds.report(&*e, arm, mix, size, made, total);
    answers.hold(arm, mix, km, size, size + committed, payload.value_size())?;
    if cut_at.is_some() {
        crate::cut::record(arm, mix, size, made, ops, total);
    }
    Ok((made, total))
}

/// `mix_in` with no limit, the series' loop: one mix in YCSB's proportions over a loaded store: `ops` operations (`mix_ops_of`,
/// divided out of core), writes batched by `MIX_BATCH` and the tail
/// flushed inside the timed region, inserts taking fresh keys past the
/// loaded range. Returns seconds.
#[allow(clippy::too_many_arguments)]
fn mix_w<const N: usize>(
    e: &mut dyn Engine,
    arm: &str,
    mix: &str,
    w: &(char, u32, u32, u32, u32, u32, KeyDist),
    seed_salt: u64,
    size: u64,
    km: &KeyMap,
    ops: u64,
    min: f64,
    inserted: &mut u64,
    payload: &Payload,
) -> Result<(u64, f64), String> {
    mix_in::<N, false>(
        e, arm, mix, w, seed_salt, size, km, ops, min, inserted, payload,
    )
}

/// `mix_in` under the run's limit (`cut`).
#[allow(clippy::too_many_arguments)]
fn mix_cut_w<const N: usize>(
    e: &mut dyn Engine,
    arm: &str,
    mix: &str,
    w: &(char, u32, u32, u32, u32, u32, KeyDist),
    seed_salt: u64,
    size: u64,
    km: &KeyMap,
    ops: u64,
    min: f64,
    inserted: &mut u64,
    payload: &Payload,
) -> Result<(u64, f64), String> {
    mix_in::<N, true>(
        e, arm, mix, w, seed_salt, size, km, ops, min, inserted, payload,
    )
}

/// `mix_w` at the keys' width, chosen once.
#[allow(clippy::too_many_arguments)]
pub(crate) fn one_mix(
    e: &mut dyn Engine,
    arm: &str,
    mix: &str,
    w: &(char, u32, u32, u32, u32, u32, KeyDist),
    seed_salt: u64,
    size: u64,
    km: &KeyMap,
    ops: u64,
    min: f64,
    inserted: &mut u64,
    payload: &Payload,
) -> Result<(u64, f64), String> {
    if crate::cut::on() {
        return by_width!(
            km.width(),
            mix_cut_w::<N>(e, arm, mix, w, seed_salt, size, km, ops, min, inserted, payload)
        );
    }
    by_width!(
        km.width(),
        mix_w::<N>(e, arm, mix, w, seed_salt, size, km, ops, min, inserted, payload)
    )
}

fn flush_mix(b: &mut Batch, e: &mut dyn Engine, insert: bool) -> Result<(), String> {
    if insert {
        b.flush(e)
    } else {
        b.flush_updates(e)
    }
}

/// A pass's reads, scans and mixes in the pass's order, over an engine that
/// models a store and holds none (`bench/examples/formfit.rs`): the read
/// pass, the threaded reads, the scan pass, the threaded scans, the first
/// family, the threaded scans again and the second family, a read-through
/// (`rewarm`) before each family, each from the
/// generator and the seed the pass itself draws with and the mixes through
/// `one_mix` itself, so a model is driven by the suite's own definition of a
/// workload and not by a copy of it. `phase` is called after each with the
/// name the row gives it and its operation count.
///
/// The threaded passes go to `e` one operation a thread a turn, which is a
/// model of a schedule: the real threads interleave as the host runs them.
/// Nothing is timed and nothing loaded; the engine is taken to hold `size`
/// keys already. Each phase is its count: what a pass makes past its count
/// to last the minimum (`stretch`) is a number of operations the host's
/// rate sets, which a model has none of.
pub fn replay_row<E: Engine>(
    e: &mut E,
    size: u64,
    plan: &Plan,
    phase: impl FnMut(&mut E, &str, u64),
) -> Result<(), String> {
    match plan.keys.key_len() {
        16 => replay_row_w::<16, E>(e, size, plan, phase),
        crate::workload::KEY_MAX => {
            apart(|| replay_row_w::<{ crate::workload::KEY_MAX }, E>(e, size, plan, phase))
        }
        w => Err(format!("no pass is built for keys of {w} bytes")),
    }
}

/// `replay_row` at the keys' width `N` (`by_width`).
fn replay_row_w<const N: usize, E: Engine>(
    e: &mut E,
    size: u64,
    plan: &Plan,
    mut phase: impl FnMut(&mut E, &str, u64),
) -> Result<(), String> {
    fn turns<const N: usize>(
        e: &mut dyn Engine,
        threads: usize,
        ops: u64,
        keys: u64,
        km: &KeyMap,
        seed: u64,
        scan: Option<usize>,
    ) -> Result<(), String> {
        let mut gens: Vec<(KeyGen, u64)> = (0..threads)
            .map(|i| {
                (
                    KeyGen::new(KeyDist::Uniform, keys, thread_seed(seed, i)),
                    share(ops, threads, i),
                )
            })
            .collect();
        let mut kb = [0u8; N];
        let mut left = ops;
        while left > 0 {
            for (g, mine) in &mut gens {
                if *mine == 0 {
                    continue;
                }
                *mine -= 1;
                left -= 1;
                km.key_into(g.next(), &mut kb);
                match scan {
                    None => e.get(&kb)?,
                    Some(n) => e.range(&kb, n)?,
                };
            }
        }
        Ok(())
    }
    let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
    let mut kb = [0u8; N];
    let km = plan.keymap(size);

    let reads = plan.divided(size);
    let mut g = KeyGen::new(KeyDist::Uniform, size, READ_SEED);
    for _ in 0..reads {
        km.key_into(g.next(), &mut kb);
        e.get(&kb)?;
    }
    phase(e, "read", reads);
    for &threads in &plan.threads {
        let ops = reads * threads as u64;
        turns::<N>(e, threads, ops, size, &km, READ_THREADED_SEED, None)?;
        phase(e, &format!("read_{threads}t"), ops);
    }

    let scans = plan.divided((size / plan.scan_len as u64).max(1));
    let scan_keys = size.saturating_sub(plan.scan_len as u64).max(1);
    let mut g2 = KeyGen::new(KeyDist::Uniform, scan_keys, SCAN_SEED);
    for _ in 0..scans {
        km.key_into(g2.next(), &mut kb);
        e.range(&kb, plan.scan_len)?;
    }
    phase(e, "scan", scans);
    let threaded_scan = |e: &mut E,
                         name: &str,
                         seed: u64,
                         phase: &mut dyn FnMut(&mut E, &str, u64)|
     -> Result<(), String> {
        for &threads in &plan.threads {
            let ops = plan.divided(size) * threads as u64;
            turns::<N>(e, threads, ops, scan_keys, &km, seed, Some(plan.scan_len))?;
            phase(e, &format!("{name}_{threads}t"), ops);
        }
        Ok(())
    };
    threaded_scan(e, "scan", SCAN_THREADED_SEED, &mut phase)?;

    let mut inserted = 0u64;
    let mix_ops = plan.divided(mix_ops_of(size));
    let mut family = |e: &mut E,
                      prefix: &str,
                      table: &[(char, u32, u32, u32, u32, u32, KeyDist); 6],
                      salt: u64,
                      phase: &mut dyn FnMut(&mut E, &str, u64)|
     -> Result<(), String> {
        for letter in MIX_ORDER {
            let w = table.iter().find(|w| w.0 == letter).unwrap();
            let mix = format!("{prefix}-{letter}");
            // The count alone: nothing is timed, so no minimum stretches it.
            one_mix(
                e,
                "replay",
                &mix,
                w,
                salt,
                size,
                &km,
                mix_ops,
                0.0,
                &mut inserted,
                &payload,
            )?;
            phase(e, &mix, mix_ops);
        }
        Ok(())
    };
    let through = |e: &mut E, phase: &mut dyn FnMut(&mut E, &str, u64)| -> Result<(), String> {
        rewarm(e, "replay", size, &km, plan)?;
        phase(e, "rewarm", reads);
        Ok(())
    };
    through(e, &mut phase)?;
    family(e, "mix100", &MIX100, 0, &mut phase)?;
    threaded_scan(e, "scan-mixed", SCAN_MIXED_SEED, &mut phase)?;
    through(e, &mut phase)?;
    family(e, "mix100s", &MIX100S, MIX100S_SEED_SALT, &mut phase)?;
    Ok(())
}

/// How a load hands a batch over: as keys written new (`Batch::flush`) or
/// as puts that replace (`Batch::flush_updates`).
type Flush = fn(&mut Batch, &mut dyn Engine) -> engines::Res<()>;

/// Load `size` keys through `order`, batched, ending with one `sync` so a
/// buffered arm's number includes getting its tail to the device once. Returns
/// (seconds, the bytes the process dirtied, from `/proc/self/io`'s
/// `write_bytes`), the second for the `loadbytes` line alone: a count of
/// pages dirtied is not what the device wrote (`ordered_load`), and the
/// p99 of its commits in microseconds: each batch's flush, its commit,
/// timed alone (the last, short batch with them, and the closing `sync`
/// not, which is the load's and no commit's).
fn load_w<const N: usize>(
    e: &mut dyn Engine,
    size: u64,
    plan: &Plan,
    payload: &Payload,
    flush: Flush,
    order: impl Fn(u64) -> u64,
) -> Result<Load, String> {
    let mut vrng = Rng::new(0xE1);
    let mut buf = Batch::with_capacity(plan.batch, payload.value_size());
    let mut kb = [0u8; N];
    let km = plan.keymap(size);
    // The drains that left a merge in flight unjoined, read on either side
    // of the load and outside its clock (`SealWaits::drains_owed`).
    let phases = std::env::var_os("SUPDB_LOAD_PHASES").is_some();
    let owed = |e: &dyn Engine| {
        e.counters()
            .iter()
            .find(|c| c.0 == "drains_owed")
            .map_or(0.0, |c| c.1)
    };
    let owed0 = if phases { owed(&*e) } else { 0.0 };
    // Before the clock, since a duet's sides meet here.
    phase_mark(e.name(), "load", "start");
    let io0 = IoCounters::read_now();
    let t = Clock::start();
    let (mut tc, mut tfirst, mut tmax, mut nc) = (0f64, 0f64, 0f64, 0usize);
    let mut commits = Hist::new();
    let flt0 = minflt_self();
    let cpu0 = thread_cpu_us();
    // PROBE: with `SUPDB_LOAD_CENSUS=N`, the engine's census by owner
    // every N commits of the load (`loadcensus`), inside its timed region;
    // never set for a row.
    let load_census: usize = std::env::var("SUPDB_LOAD_CENSUS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    for i in 0..size {
        km.key_into(order(i), &mut kb);
        buf.push_key(&kb, payload.get(&mut vrng));
        if buf.len() == plan.batch {
            let t0 = Clock::start();
            flush(&mut buf, e)?;
            let el = t0.elapsed();
            commits.record(el.as_nanos() as u64);
            let d = el.as_secs_f64();
            if nc == 0 {
                tfirst = d;
            }
            tmax = tmax.max(d);
            tc += d;
            nc += 1;
            if load_census > 0 && nc.is_multiple_of(load_census) {
                census_line("loadcensus", e.name(), &nc.to_string(), &*e, false);
            }
        }
    }
    let t0 = Clock::start();
    let last = !buf.is_empty();
    flush(&mut buf, e)?;
    let el = t0.elapsed();
    if last {
        commits.record(el.as_nanos() as u64);
    }
    tc += el.as_secs_f64();
    let flt_c = minflt_self().saturating_sub(flt0);
    let cpu_c = thread_cpu_us().saturating_sub(cpu0);
    phase_mark(e.name(), "load", "sync");
    // What the background still has to merge at the sync's start, which a
    // sync that does not join a merge leaves past the cell
    // (`Db::merge_in_flight_bytes`): read under the phases line alone, and
    // its read taken off the load's clock.
    let (at_sync, tread) = if phases {
        let tr = Clock::start();
        let c = e.counters();
        let get = |n: &str| c.iter().find(|x| x.0 == n).map_or(0.0, |x| x.1);
        (
            (get("merges_in_flight"), get("merge_in_flight_mb")),
            tr.elapsed().as_secs_f64(),
        )
    } else {
        ((0.0, 0.0), 0.0)
    };
    let ts = Clock::start();
    e.sync()?;
    let tsync = ts.elapsed().as_secs_f64();
    let secs = t.elapsed().as_secs_f64() - tread;
    phase_mark(e.name(), "load", "end");
    let flt_s = minflt_self().saturating_sub(flt0 + flt_c);
    let cpu_s = thread_cpu_us().saturating_sub(cpu0 + cpu_c);
    // The load's own counters, as `SUPDB_LAG_COUNTERS` is the lag sweep's:
    // the commits' time, the first and the slowest commit, and the closing
    // sync, each with the writer's CPU and faults, which is where the
    // buffered arm's loss at the small rungs sat -- a drain of 8-9 ms
    // against a comparator's one fdatasync of 2 -- and where its loss at
    // the large ones did: commits at the same fault count in every rep
    // and two to four times the CPU in some.
    if phases {
        eprintln!(
            "loadphases {} size {} commits {} ms {:.2} first {:.2} max {:.2} sync {:.2} total {:.2} | commits cpu {:.1} flt {} | sync cpu {:.1} flt {} | drains_owed {} | in_flight_at_sync {} mb {:.0}",
            e.name(), size, nc, tc * 1e3, tfirst * 1e3, tmax * 1e3, tsync * 1e3, secs * 1e3,
            cpu_c as f64 / 1e3, flt_c, cpu_s as f64 / 1e3, flt_s, owed(&*e) - owed0,
            at_sync.0, at_sync.1
        );
    }
    let dirtied = IoCounters::read_now().since(&io0).write_bytes;
    Ok((secs, dirtied, commits))
}

/// A tail of a timed loop's operations: its p99 in microseconds and the
/// samples it was taken over, which say what quantile it can hold.
#[derive(Clone, Copy, Debug)]
pub struct Tail {
    pub p99_us: f64,
    pub n: u64,
}

impl Tail {
    /// The tail of the operations `h` timed.
    pub fn of(h: &Hist) -> Tail {
        Tail {
            p99_us: h.percentile(99.0) as f64 / 1e3,
            n: h.len(),
        }
    }
}

/// `load_w` at the keys' width, chosen once.
pub(crate) fn load(
    e: &mut dyn Engine,
    size: u64,
    plan: &Plan,
    payload: &Payload,
    flush: Flush,
    order: impl Fn(u64) -> u64,
) -> Result<Load, String> {
    by_width!(
        plan.keys.key_len(),
        load_w::<N>(e, size, plan, payload, flush, order)
    )
}

/// The log floor at a sitting's start: numbered keys and the plan's values,
/// framed as length-prefixed key and value, appended to one fresh file in
/// batches of `plan.batch` with one `fdatasync` closing each. Records per
/// second. The gate's control over the host's device, the same in every row;
/// what a durable load is read beside is taken beside it (`rung_wal_floor`).
fn wal_floor(root: &Path, plan: &Plan, payload: &Payload) -> Result<f64, String> {
    let path = root.join("wal-floor.dat");
    let _ = std::fs::remove_file(&path);
    let mut f = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let km = KeyMap::numbered();
    let rate = log_batches::<KEY_SIZE>(&mut f, plan, &km, payload, true);
    drop(f);
    let _ = std::fs::remove_file(&path);
    rate
}

/// The workload of `rung_wal_floor`'s cell.
pub const WAL_FLOOR_RUNG: &str = "wal-floor-rung";

/// What the device takes of a rung's own records: the plan's keys and values
/// written over a file that already has its length and its blocks, one
/// `fdatasync` a batch, once a rep of each rung. Records per second. It is a
/// reference and not a bound: a device's speed moves between this and a load,
/// and an engine may write less than a frame of every record.
fn rung_wal_floor(root: &Path, plan: &Plan, size: u64, payload: &Payload) -> Result<f64, String> {
    let path = root.join("wal-floor-rung.dat");
    let _ = std::fs::remove_file(&path);
    let mut f = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let km = plan.keymap(size);
    let rate = by_width!(km.width(), written_twice::<N>(&mut f, plan, &km, payload));
    drop(f);
    let _ = std::fs::remove_file(&path);
    rate
}

/// The batches written once to give the log its length, that length synced,
/// and again from its start, timed.
fn written_twice<const N: usize>(
    log: &mut impl Log,
    plan: &Plan,
    km: &KeyMap,
    payload: &Payload,
) -> Result<f64, String> {
    log_batches::<N>(log, plan, km, payload, false)?;
    log.rewind().map_err(|e| e.to_string())?;
    log_batches::<N>(log, plan, km, payload, true)
}

/// A log the floors write: a file, or in a test what was asked of one.
trait Log {
    fn append(&mut self, batch: &[u8]) -> std::io::Result<()>;
    fn barrier(&mut self) -> std::io::Result<()>;
    /// Its length and blocks durable, and the next write at its start.
    fn rewind(&mut self) -> std::io::Result<()>;
}

impl Log for std::fs::File {
    fn append(&mut self, batch: &[u8]) -> std::io::Result<()> {
        self.write_all(batch)
    }
    fn barrier(&mut self) -> std::io::Result<()> {
        self.sync_data()
    }
    fn rewind(&mut self) -> std::io::Result<()> {
        self.sync_all()?;
        std::io::Seek::rewind(self)
    }
}

/// `WAL_FLOOR_BATCHES` batches of the plan's, framed, a barrier closing each
/// where `barriers`: the records a second.
fn log_batches<const N: usize>(
    log: &mut impl Log,
    plan: &Plan,
    km: &KeyMap,
    payload: &Payload,
    barriers: bool,
) -> Result<f64, String> {
    let mut vrng = Rng::new(0xF10);
    let mut kb = [0u8; N];
    let mut buf: Vec<u8> = Vec::with_capacity(plan.batch * (N + plan.value_size + 8));
    let records = WAL_FLOOR_BATCHES * plan.batch as u64;
    let t = Instant::now();
    for i in 0..records {
        km.key_into(i, &mut kb);
        let v = payload.get(&mut vrng);
        buf.extend_from_slice(&(kb.len() as u32).to_le_bytes());
        buf.extend_from_slice(&kb);
        buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
        buf.extend_from_slice(v);
        if (i + 1) % plan.batch as u64 == 0 {
            log.append(&buf).map_err(|e| e.to_string())?;
            if barriers {
                log.barrier().map_err(|e| e.to_string())?;
            }
            buf.clear();
        }
    }
    Ok(records as f64 / t.elapsed().as_secs_f64())
}

/// The sequential-read floor: a file of `bytes`, mapped and walked once
/// front to back, every word touched. Bytes per second. On the second and
/// later reps a file that fits in memory is served from the page cache,
/// which is also what a store that fits in memory sees; at `full` the file
/// does not fit and neither does the store.
fn scan_floor(root: &Path, bytes: u64) -> Result<f64, String> {
    let path = write_scan_floor(root, bytes)?;
    let f = std::fs::File::open(&path).map_err(|e| e.to_string())?;
    // SAFETY: the file is private to this process and not written while mapped.
    let map = unsafe { memmap2::Mmap::map(&f) }.map_err(|e| e.to_string())?;
    let t = Instant::now();
    let mut acc = 0u64;
    for w in map.as_chunks::<8>().0 {
        acc = acc.wrapping_add(u64::from_le_bytes(*w));
    }
    let secs = t.elapsed().as_secs_f64();
    std::hint::black_box(acc);
    Ok(bytes as f64 / secs)
}

/// The scan floor's file under `root`, `bytes` long and synced, written
/// where it is not there at that length already. Public so that a bounded
/// run writes it before it enters its bound: the write's dirty pages would
/// be charged to the group, and a bound the floor file cannot fit is a
/// group whose first act is reclaiming what the floor is about to read.
/// The pages stay in the cache, which is the in-core floor's shape; a
/// bounded run drops them itself (`drop_cache`), since the advice refuses
/// off Linux. Returns the path.
pub fn write_scan_floor(root: &Path, bytes: u64) -> Result<PathBuf, String> {
    let path = root.join("scan-floor.dat");
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) != bytes {
        let _ = std::fs::remove_file(&path);
        let mut f = std::fs::File::create(&path).map_err(|e| e.to_string())?;
        let mut rng = Rng::new(0xF20);
        let mut chunk = vec![0u8; 1 << 20];
        let mut left = bytes;
        while left > 0 {
            for w in chunk.as_chunks_mut::<8>().0 {
                *w = rng.next().to_le_bytes();
            }
            let n = (left as usize).min(chunk.len());
            f.write_all(&chunk[..n]).map_err(|e| e.to_string())?;
            left -= n as u64;
        }
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
    }
    Ok(path)
}

/// The seek floors' sample: `SEEK_FLOOR_READS` reads of one page each at
/// page-aligned offsets drawn uniformly over the file, the same offsets
/// every call (a fixed seed), so the second floor reads what the first
/// read. A thousand reads is a few milliseconds warm and a second or two
/// cold, and a p99 over a thousand is the tenth-slowest read, which is a
/// latency and not one sample of the host's worst minute.
const SEEK_FLOOR_READS: usize = 1024;
const SEEK_READ_BYTES: usize = 4096;

/// One seek floor's figures: the latency of a read at the median and the
/// ninety-ninth percentile, and the device bytes the thread read over
/// the bytes the floor asked for, which is readahead's share --
/// `posix_fadvise(RANDOM)` asks for one, and the amplification says
/// whether the kernel gave it.
struct SeekFloor {
    p50_us: f64,
    p99_us: f64,
    amplification: f64,
}

/// Drop `path`'s pages from the page cache (`POSIX_FADV_DONTNEED`), so
/// the next read of them is the device's: the advice drops clean pages
/// only, which is why the writer syncs first, and it drops pages mapped
/// by nobody, which is why the scan floor's mapping is gone before the
/// seek floor runs. Public for the bounded run's drop of the floor file
/// it wrote before entering its bound; the advice refuses off Linux, so
/// an unbounded run never calls it.
pub fn drop_cache(path: &Path) -> Result<(), String> {
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    fadvise(&f, FADV_DONTNEED).map_err(|e| format!("{}: fadvise DONTNEED: {e}", path.display()))
}

/// The random-read floor: `SEEK_FLOOR_READS` preads of a page at
/// page-aligned offsets of the scan floor's file, each timed on its own,
/// under `POSIX_FADV_RANDOM` so the kernel's readahead stays out of them.
/// Run after `drop_cache` it is the device's own random read, which is
/// what every out-of-core point read costs before the engine adds
/// anything; run again over the same offsets after a second drop it says
/// whether the host serves the second read from a cache the guest cannot
/// see, which is the floor's reason for being two-sided in the gate
/// (`gate::is_seek_floor`).
fn seek_floor(path: &Path) -> Result<SeekFloor, String> {
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let pages = len / SEEK_READ_BYTES as u64;
    if pages == 0 {
        return Err(format!(
            "{}: {len} bytes is shorter than one page, so there is nothing to seek in",
            path.display()
        ));
    }
    fadvise(&f, FADV_RANDOM).map_err(|e| format!("{}: fadvise RANDOM: {e}", path.display()))?;
    let mut rng = Rng::new(0x5EEC);
    let mut buf = [0u8; SEEK_READ_BYTES];
    let mut us: Vec<f64> = Vec::with_capacity(SEEK_FLOOR_READS);
    let read0 = thread_read_bytes().ok_or(THREAD_IO_MISSING)?;
    for _ in 0..SEEK_FLOOR_READS {
        let off = (rng.next() % pages) * SEEK_READ_BYTES as u64;
        let t = Instant::now();
        f.read_exact_at(&mut buf, off).map_err(|e| e.to_string())?;
        us.push(t.elapsed().as_secs_f64() * 1e6);
        std::hint::black_box(&buf);
    }
    let read = thread_read_bytes()
        .ok_or(THREAD_IO_MISSING)?
        .saturating_sub(read0);
    us.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let at = |pct: f64| us[((us.len() as f64 * pct / 100.0) as usize).min(us.len() - 1)];
    Ok(SeekFloor {
        p50_us: at(50.0),
        p99_us: at(99.0),
        amplification: read as f64 / (SEEK_FLOOR_READS * SEEK_READ_BYTES) as f64,
    })
}

#[cfg(target_os = "linux")]
const FADV_RANDOM: libc::c_int = libc::POSIX_FADV_RANDOM;
#[cfg(target_os = "linux")]
const FADV_DONTNEED: libc::c_int = libc::POSIX_FADV_DONTNEED;
#[cfg(not(target_os = "linux"))]
const FADV_RANDOM: libc::c_int = 0;
#[cfg(not(target_os = "linux"))]
const FADV_DONTNEED: libc::c_int = 0;

/// `posix_fadvise` over the whole of `f`. Linux only: the seek floors run
/// under a bound, which is a Linux cgroup, and on any other host a floor
/// that could not drop the cache would read the cache and call it the
/// device, so the call refuses there instead.
#[cfg(target_os = "linux")]
fn fadvise(f: &std::fs::File, advice: libc::c_int) -> std::io::Result<()> {
    // SAFETY: advice on a descriptor this process holds open; the
    // call reads nothing and writes nothing of ours.
    let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, advice) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(rc))
    }
}

#[cfg(not(target_os = "linux"))]
fn fadvise(_f: &std::fs::File, _advice: libc::c_int) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "posix_fadvise is not available on this platform",
    ))
}

/// A fresh anonymous mapping the page floor touched, held until the row
/// ends. Pages freed are cheap again for whoever allocates next -- that
/// is what the floor measures -- so a floor that freed its pages would
/// hand the pass after it a cheaper load than the pass before had, and a
/// control that moves what it controls is not one.
struct FreshPages {
    ptr: *mut u8,
    len: usize,
}

impl Drop for FreshPages {
    fn drop(&mut self) {
        // SAFETY: the mapping `page_floor` made, unmapped once.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

/// Where the runner reads every arm's store through before a timed phase
/// (`rewarm`): before every phase whose predecessor
/// differs by arm. Before each mix family: an arm with no ordered
/// scan runs neither the scan passes nor E nor the lag sweep's scans, so
/// FASTER's first mix follows its threaded reads where every other arm's
/// follows its threaded scans, and its scrambled family follows its D
/// where theirs follows the threaded scans after the mixes. Three threads
/// scanning the store a hundred times over push out of the last-level
/// cache what scans never read, a point read's slot table among it, and
/// the first touches of the mix after them wait on memory where the arm
/// with no scans has its index in the cache. And before each of the lag
/// sweep's bursts that writes, which follows the scans of the point before,
/// or for FASTER and the arm beside it the burst before (`scanned_at`). `SUPDB_REWARM` prices it, never set for a
/// row: `none`, or the places to read through at, comma-separated, of
/// `mixes`, `scrambled` and `lag`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RewarmAt {
    mixes: bool,
    scrambled: bool,
    lag: bool,
}

impl RewarmAt {
    fn from_env() -> RewarmAt {
        RewarmAt::parse(std::env::var("SUPDB_REWARM").ok().as_deref())
    }

    /// Every place where the variable is unset, and the places it
    /// names where it is set, so that `none` or an empty value names none.
    fn parse(v: Option<&str>) -> RewarmAt {
        match v {
            None => RewarmAt {
                mixes: true,
                scrambled: true,
                lag: true,
            },
            Some(v) => {
                let has = |p: &str| v.split(',').any(|x| x.trim() == p);
                RewarmAt {
                    mixes: has("mixes"),
                    scrambled: has("scrambled"),
                    lag: has("lag"),
                }
            }
        }
    }
}

/// The seed of the read-through's keys (`rewarm`), apart from the read
/// pass's and every mix's.
const REWARM_SEED: u64 = 0x2E3A;

/// Every arm's store read through outside every clock, the same for every
/// arm: the read pass's count of point reads, each of a key drawn
/// uniformly over the loaded set, each of which holds a value of the
/// suite's size whatever the mixes before wrote over it -- a mix only
/// replaces a loaded key's value and inserts above them -- so the bytes are
/// held to that, as the threaded reads' are. What the phase after it meets
/// is then the store a read pass has just been through, whatever ran
/// before: the state an arm with no scans was always in before its mixes,
/// its threaded reads being their predecessor, and one no replacement
/// policy of the cache can keep from a scanning arm, since it reads the
/// arm's own structures with the arm's own reads. A sweep of a buffer of
/// no store's, twice the last-level cache, was the first form of the step
/// and did not do it: read once a line at a time, the buffer did not
/// displace the lines the reads before had reused, and the mix after the
/// threaded scans waited on its slot table as before. One, the count
/// `OnePass::rewarms` takes.
fn rewarm_w<const N: usize>(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    km: &KeyMap,
    plan: &Plan,
) -> Result<u32, String> {
    let reads = plan.divided(size);
    let mut kb = [0u8; N];
    let mut g = KeyGen::new(KeyDist::Uniform, size, REWARM_SEED);
    let mut bytes = 0u64;
    phase_mark(arm, "rewarm", "start");
    for _ in 0..reads {
        km.key_into(g.next(), &mut kb);
        bytes += e.get(&kb)? as u64;
    }
    phase_mark(arm, "rewarm", "end");
    let want = reads * plan.value_size as u64;
    if bytes != want {
        return Err(format!(
            "{arm} at {size}: the read-through before a phase read back {bytes} bytes \
             over {reads} loaded keys of {} bytes each; a read over a different store is not one",
            plan.value_size
        ));
    }
    Ok(1)
}

/// `rewarm_w` at the keys' width, chosen once.
pub(crate) fn rewarm(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    km: &KeyMap,
    plan: &Plan,
) -> Result<u32, String> {
    by_width!(km.width(), rewarm_w::<N>(e, arm, size, km, plan))
}

/// The workload of the cold point reads (`cold_reads`), named apart from
/// the read pass and from C, which is read warm, on a store read through.
pub const COLD_WORKLOAD: &str = "read-cold";

/// The gets a round of the cold reads makes after its churn. The price of
/// a cold get falls as the round goes, for every arm, as the store's upper
/// levels and pages come back into the caches: a third to two fifths down
/// over the first 512 gets at a hundred thousand keys
/// (`examples/cold_curve.rs`), so a round is kept to the first stretch of
/// that curve and every round meets the machine as the churn left it.
pub const COLD_ROUND: u64 = 256;

/// The rounds of the cold reads, each paired with a round of as many fresh
/// keys read without a churn before it: thirty-two, so that the sign test
/// over the pairs resolves at 23 of 32. Sixteen resolved at 13 and took a
/// second attempt in two passes of 88 at ten thousand keys, where a cold
/// round read some 1.25x its control and was the slower in 92% of pairs; a
/// row is some 360 passes, and two failed attempts end it.
pub const COLD_ROUNDS: usize = 32;

/// The seed of the order the cold reads take the keys in, apart from every
/// other phase's.
const COLD_SEED: u64 = 0xC01D;

/// What the cold reads measured: the timed gets and their seconds, the
/// round and the rounds, the mean prices of a get cold and in the
/// unchurned rounds beside them, and the rounds the cold one was slower.
#[derive(Debug)]
pub struct ColdReads {
    pub reads: u64,
    pub secs: f64,
    pub round: u64,
    pub rounds: usize,
    pub cold_ns: f64,
    pub unchurned_ns: f64,
    pub slower: usize,
    /// Who else ran across the unchurned rounds and across the churned
    /// ones, each summed over its timed reads alone (`Window`).
    pub unchurned_window: Window,
    pub cold_window: Window,
    /// Where the cell was taken again, the attempt the machine disturbed.
    pub first: Option<Box<ColdReads>>,
}

/// A cold cell as `cold_reads` ends it: read, its premise held, or
/// refused, its premise failed in both attempts.
pub enum ColdCell {
    Read(ColdReads),
    Refused(ColdRefusal),
}

/// A cold cell whose premise failed twice: both attempts, the second
/// holding the first, and the refusal's words. No rate of it is a sample:
/// its reads cannot say they were cold.
pub struct ColdRefusal {
    pub last: ColdReads,
    pub words: String,
}

impl ColdRefusal {
    /// The refusal as a row names it, at the rep the run gives it.
    pub fn named(&self, arm: &str, size: u64, rep: usize) -> crate::row::ColdRefused {
        let first = self
            .last
            .first
            .as_deref()
            .expect("a refusal is a second attempt's, which holds the first");
        crate::row::ColdRefused {
            arm: arm.to_string(),
            size,
            rep,
            rounds: self.last.rounds,
            first_slower: first.slower,
            first_cold_ns: first.cold_ns,
            first_unchurned_ns: first.unchurned_ns,
            slower: self.last.slower,
            cold_ns: self.last.cold_ns,
            unchurned_ns: self.last.unchurned_ns,
            words: self.words.clone(),
        }
    }
}

/// A stretch of the reading thread's work and what ran beside it: its
/// wall, its own CPU, the CPU of every other thread of the process that
/// lived across it (`others_ran`), and the times it was taken off its core
/// with work left, in microseconds and a count. A read slower than its CPU
/// waited; one beside another thread's CPU shared the machine with it.
#[derive(Clone, Copy, Default, Debug)]
pub struct Window {
    pub wall_us: u64,
    pub own_cpu_us: u64,
    pub others_cpu_us: u64,
    pub preempted: u64,
}

impl Window {
    fn add(&mut self, f: impl FnOnce() -> Result<f64, String>) -> Result<f64, String> {
        let (t0, own0, others0, (_, inv0)) = (
            Instant::now(),
            thread_cpu_us(),
            others_cpu(),
            thread_switches(),
        );
        let got = f()?;
        let (own, others1, (_, inv)) = (thread_cpu_us() - own0, others_cpu(), thread_switches());
        self.wall_us += t0.elapsed().as_micros() as u64;
        self.own_cpu_us += own;
        self.others_cpu_us += others_ran(&others0, &others1, own);
        self.preempted += inv.saturating_sub(inv0);
        Ok(got)
    }
}

/// The CPU the process's other threads have used, for `others_ran`: on
/// Linux each thread's own, by id, from its `schedstat`; elsewhere the
/// process's whole, beside the calling thread's.
pub enum OthersCpu {
    Threads(std::collections::BTreeMap<u32, u64>),
    Process(u64),
}

pub fn others_cpu() -> OthersCpu {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: a system call that takes nothing and returns this thread's id.
        let me = unsafe { libc::gettid() } as u32;
        let mut m = std::collections::BTreeMap::new();
        if let Ok(dir) = std::fs::read_dir("/proc/self/task") {
            for e in dir.flatten() {
                let Ok(tid) = e.file_name().to_string_lossy().parse::<u32>() else {
                    continue;
                };
                if tid == me {
                    continue;
                }
                let ns = std::fs::read_to_string(e.path().join("schedstat"))
                    .ok()
                    .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse().ok()));
                if let Some(ns) = ns {
                    m.insert(tid, ns);
                }
            }
        }
        OthersCpu::Threads(m)
    }
    #[cfg(not(target_os = "linux"))]
    {
        OthersCpu::Process(process_cpu_us())
    }
}

/// Microseconds the other threads ran between two readings, the calling
/// thread having run `own` of them: on Linux the threads present at both
/// alone. A thread that ended between them is not counted, nor is one that
/// began: the process's clock books a thread's last stretch when it exits,
/// which for the churn's threads (`churn_caches`) came after their join and
/// inside the cold round that followed, 17-59 ms over a cell's 32 cold
/// rounds where every thread that outlived the cell ran under one
/// (`examples/cold_sign.rs`), and was read as the store's threads running.
pub fn others_ran(before: &OthersCpu, after: &OthersCpu, own: u64) -> u64 {
    match (before, after) {
        (OthersCpu::Threads(a), OthersCpu::Threads(b)) => {
            b.iter()
                .filter_map(|(t, ns)| a.get(t).map(|was| ns.saturating_sub(*was)))
                .sum::<u64>()
                / 1000
        }
        (OthersCpu::Process(a), OthersCpu::Process(b)) => b.saturating_sub(*a).saturating_sub(own),
        _ => unreachable!("two readings of one platform"),
    }
}

impl std::fmt::Display for Window {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "wall {} us, own cpu {}, others' cpu {}, preempted {}",
            self.wall_us, self.own_cpu_us, self.others_cpu_us, self.preempted
        )
    }
}

/// The churn's buffers, made on a cell's first churn and held for its
/// rounds, so that a churn is a walk of memory and not the faults and
/// zeroing of fresh pages: the machine's last-level cache in all -- the L3
/// as `Machine` read it (`cold_cache_bytes`) -- split across a buffer a
/// core. Given back at the cell's end (`release_churn_buffers`):
/// held for the process, they moved FASTER's lag bursts on the fresh store
/// after the cell 1.11-1.37x faster in two sittings with the cells before
/// it at 1.00-1.10, and given back, 0.82-1.14x either way.
static CHURN_BUFS: std::sync::Mutex<Vec<Vec<u8>>> = std::sync::Mutex::new(Vec::new());

/// The last-level cache the churn walks over, as `Machine` read it: the
/// L3, and none where it read no L3. Apple's chips report none, their
/// cache past the cores' L2 being one no counter names, and a churn the
/// size of their L2 did not take: the macOS runner refused the cell in both
/// attempts, the churned rounds the slower in 11 and 15 of 32. Where none
/// was read the cell is left out (`cold_reads_run`), as the device's bytes
/// are where no device can be read, and never sized from another cache.
pub fn cold_cache_bytes() -> Option<usize> {
    let l3 = crate::machine::Machine::detect().l3;
    (l3 > 0).then_some(l3)
}

/// The cold cell a test hands the pass in place of the machine's
/// (`SUPDB_BENCH_COLD_CELL`), so that what a row does with a read cell and
/// with a refused one is held on any host: `refuse` refuses every cell,
/// `alternate` refuses each arm's first cell in the process and reads the
/// next, and so on by turns. A read cell is 32 rounds of 32 gets at a
/// microsecond each; a refused one the same, slower in none of its rounds.
/// None where the variable is unset, which every real run is.
fn cold_cell_seam(arm: &str) -> Option<ColdCell> {
    static TURNS: std::sync::Mutex<Vec<(String, usize)>> = std::sync::Mutex::new(Vec::new());
    let mode = std::env::var("SUPDB_BENCH_COLD_CELL").ok()?;
    let mut turns = TURNS.lock().unwrap_or_else(|e| e.into_inner());
    let turn = match turns.iter_mut().find(|(a, _)| a == arm) {
        Some((_, n)) => {
            *n += 1;
            *n
        }
        None => {
            turns.push((arm.to_string(), 0));
            0
        }
    };
    let refuse = match mode.as_str() {
        "refuse" => true,
        "alternate" => turn % 2 == 0,
        other => panic!("SUPDB_BENCH_COLD_CELL={other}: refuse or alternate"),
    };
    let cell = |slower: usize, first: Option<Box<ColdReads>>| ColdReads {
        reads: 32 * 32,
        secs: 32.0 * 32.0 * 1e-6,
        round: 32,
        rounds: COLD_ROUNDS,
        cold_ns: 1000.0,
        unchurned_ns: if slower == 0 { 2000.0 } else { 500.0 },
        slower,
        unchurned_window: Window::default(),
        cold_window: Window::default(),
        first,
    };
    Some(if refuse {
        ColdCell::Refused(ColdRefusal {
            last: cell(0, Some(Box::new(cell(0, None)))),
            words: format!("{arm}: refused by SUPDB_BENCH_COLD_CELL={mode}"),
        })
    } else {
        ColdCell::Read(cell(COLD_ROUNDS, None))
    })
}

/// Whether a pass reads the cold cell: asked for, in core, and on a
/// machine whose last-level cache was read (`cold_cache_bytes`).
pub fn cold_reads_run(passes: &Passes, plan: &Plan) -> bool {
    passes.read_cold && plan.bound.is_none() && cold_cache_bytes().is_some()
}

/// Every core's caches walked over by memory of no store's: a thread a
/// core, each over its share of the last-level cache's bytes a cache line
/// at a time, writing each line, twice. Once over the cache's bytes did not
/// do it (`rewarm`'s entry on a sweep read once); four passes, or a buffer
/// of the cache a thread, read the cold gets no slower than two passes of a
/// share, at ten times the walk (`examples/cold_curve.rs`).
pub fn churn_caches() {
    churn_caches_of(
        cold_cache_bytes().expect("a churn on a machine that read its last-level cache"),
    );
}

/// `churn_caches` over `total` bytes in all, split across a buffer a core.
pub fn churn_caches_of(total: usize) {
    let m = crate::machine::Machine::detect();
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let llc = total;
    let share = (llc / cores).max(m.cache_line.max(64));
    let mut bufs = CHURN_BUFS.lock().unwrap_or_else(|e| e.into_inner());
    if bufs.len() != cores || bufs.iter().any(|b| b.len() != share) {
        *bufs = (0..cores).map(|_| vec![1u8; share]).collect();
    }
    let line = m.cache_line.max(1);
    std::thread::scope(|s| {
        for b in bufs.iter_mut() {
            s.spawn(move || {
                let mut x = 0u64;
                for _ in 0..2 {
                    for i in (0..b.len()).step_by(line) {
                        x = x.wrapping_add(b[i] as u64);
                        b[i] = x as u8;
                    }
                }
                std::hint::black_box(x);
            });
        }
    });
}

/// Point reads on a cold machine, on a store read through first
/// (`rewarm`): `COLD_ROUNDS` rounds of `COLD_ROUND`
/// gets, each of a key no get of the attempt read before, each round after
/// the machine's churn and timed; and first, before any churn, as many rounds of other
/// fresh keys on the machine as the phases before left it, timed apart and
/// never in the rate, each the pair of the churned round of its index. An
/// unchurned round read between two churned ones began on the caches the
/// churn before it left, and read within a fifth of them. The premise is
/// held at the fixture, per arm and per pass: the churned rounds read
/// slower than the unchurned ones beside them, by the sign test at the
/// pairing's level, or the cell cannot say its reads were cold and is the
/// warm one under another name. A control that fails it is taken again
/// once, the store read through first; a second failure refuses the cell
/// (`ColdCell::Refused`), which the pass leaves out of its row, named with
/// both attempts' counts, and the run goes on. A refusal is a verdict on
/// one cell, and the host can earn it as well as the store: in about a
/// fifth of the attempts at ten thousand keys here the reader's warm reads
/// cost near memory's price for the whole attempt, a chase of the
/// harness's own memory slow beside them in step (r 0.87-0.94), on every
/// vCPU and more often after they idled, and the arm whose cold get adds
/// the fewest misses, FASTER's, fails that attempt most
/// (`examples/cold_sign.rs`). So a cell refused in one rep is the host's
/// placement, and one refused in every rep of an arm's rung is the store's
/// or the churn's, which the gate fails (`gate::Report::cold_refused`);
/// the churn itself is held to evicting memory of no store's by a test of
/// its own (`tests/cold.rs`). Errors that are not the premise's -- bytes
/// read back that are not the store's, a store too small -- end the pass.
/// A store of fewer keys than the two sets of rounds take reads shorter
/// rounds; one of fewer than `2 * COLD_ROUNDS` keys reads none.
/// `before` runs ahead of every round: `churn_before_cold` on every real
/// path, and a test's liar on the others. `time` takes each round's
/// measured seconds, with the step the round was, and gives the seconds
/// the cell counts: the measurement itself on every real path
/// (`cold_reads`), and a test's script of the rounds' prices on the others
/// (`cold_reads_timed`).
fn cold_reads_w<const N: usize>(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    km: &KeyMap,
    plan: &Plan,
    before: &mut dyn FnMut(ColdStep),
    time: &mut dyn FnMut(ColdStep, f64) -> f64,
) -> Result<ColdCell, String> {
    let round = COLD_ROUND.min(size / (2 * COLD_ROUNDS as u64));
    if round == 0 {
        return Err(format!(
            "{arm} at {size}: the cold reads need {} keys and the store holds {size}",
            2 * COLD_ROUNDS
        ));
    }
    let order = Permutation::new(size, COLD_SEED);
    let mut next = (0..size).map(|i| order.at(i));
    let control_keys: Vec<Vec<u64>> = (0..COLD_ROUNDS)
        .map(|_| next.by_ref().take(round as usize).collect())
        .collect();
    let cold_keys: Vec<Vec<u64>> = (0..COLD_ROUNDS)
        .map(|_| next.by_ref().take(round as usize).collect())
        .collect();
    let mut kb = [0u8; N];
    let mut timed = |e: &mut dyn Engine, keys: &[u64]| -> Result<f64, String> {
        let t = Instant::now();
        let mut bytes = 0u64;
        for &k in keys {
            km.key_into(k, &mut kb);
            bytes += e.get(&kb)? as u64;
        }
        let secs = t.elapsed().as_secs_f64();
        let want = keys.len() as u64 * plan.value_size as u64;
        if bytes != want {
            return Err(format!(
                "{arm} at {size}: the cold reads read back {bytes} bytes over {} loaded keys \
                 of {} bytes each; a read over a different store is not one",
                keys.len(),
                plan.value_size
            ));
        }
        Ok(secs)
    };
    let reads = round * COLD_ROUNDS as u64;
    let mut first: Option<ColdReads> = None;
    for attempt in 0..2u8 {
        // One state for every arm, whatever ran before: the store read
        // through by the arm's own reads (`rewarm`), its pages mapped and
        // its lines in the caches. Over a store just loaded, LMDB's
        // unchurned rounds were the first touches of its mapped pages,
        // faults dearer than the churned rounds after them. After it every
        // key stands as a fresh one does, so a second attempt reads the
        // same keys.
        rewarm(e, arm, size, km, plan)?;
        phase_mark(arm, COLD_WORKLOAD, "start");
        let (mut uw, mut cw) = (Window::default(), Window::default());
        let mut control = Vec::with_capacity(COLD_ROUNDS);
        for b in &control_keys {
            let step = ColdStep::Control(attempt);
            before(step);
            control.push(uw.add(|| timed(e, b).map(|s| time(step, s)))?);
        }
        let mut churned = Vec::with_capacity(COLD_ROUNDS);
        for a in &cold_keys {
            let step = ColdStep::Cold(attempt);
            before(step);
            churned.push(cw.add(|| timed(e, a).map(|s| time(step, s)))?);
        }
        phase_mark(arm, COLD_WORKLOAD, "end");
        let slower = churned.iter().zip(&control).filter(|(c, u)| c > u).count();
        let cold: f64 = churned.iter().sum();
        let got = ColdReads {
            reads,
            secs: cold,
            round,
            rounds: COLD_ROUNDS,
            cold_ns: cold * 1e9 / reads as f64,
            unchurned_ns: control.iter().sum::<f64>() * 1e9 / reads as f64,
            slower,
            unchurned_window: uw,
            cold_window: cw,
            first: first.take().map(Box::new),
        };
        if cold_premise_holds(slower) {
            release_churn_buffers();
            return Ok(ColdCell::Read(got));
        }
        // An attempt the machine disturbed is taken again once, the
        // whole of it in its order, so that the second is the first's
        // procedure and no bias of its own: a control read later than its
        // cold rounds, straight after a read-through, read a few percent
        // faster than they did with no churn at all, and a churn that took
        // nothing then passed. The forms arm's control has read as dear as
        // its cold rounds once in fifty passes, its thread's own CPU
        // doubled across it with the engine's counts unchanged; every
        // other arm's, once in some eight hundred.
        if attempt == 1 {
            release_churn_buffers();
            let was = got.first.as_ref().map_or(String::new(), |f| {
                format!(
                    "; the attempt before it slower in {} of {COLD_ROUNDS}, {:.0} ns against {:.0}",
                    f.slower, f.cold_ns, f.unchurned_ns
                )
            });
            let words = format!(
                "{arm} at {size}: the cold reads were slower than the unchurned rounds beside \
                 them in {slower} of {COLD_ROUNDS}, {:.0} ns a get against {:.0} (unchurned: {}; \
                 cold: {}){was}: the cell cannot say its reads were cold, and a cold cell that \
                 cannot say so is the warm one",
                got.cold_ns, got.unchurned_ns, got.unchurned_window, got.cold_window
            );
            return Ok(ColdCell::Refused(ColdRefusal { last: got, words }));
        }
        first = Some(got);
    }
    unreachable!("the second attempt returns")
}

/// `cold_reads_w` at the keys' width, chosen once, each round counted at
/// the time it took.
pub fn cold_reads(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    km: &KeyMap,
    plan: &Plan,
    before: &mut dyn FnMut(ColdStep),
) -> Result<ColdCell, String> {
    cold_reads_timed(e, arm, size, km, plan, before, &mut |_, secs| secs)
}

/// `cold_reads` with each round's seconds given by `time`, from the step
/// the round was and the seconds it took: a test's, so that the cell's
/// rescue of a disturbed attempt, its refusal and its pairs are held to
/// prices the test sets and not to what the host's caches did. The reads
/// are made all the same, and their bytes checked.
pub fn cold_reads_timed(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    km: &KeyMap,
    plan: &Plan,
    before: &mut dyn FnMut(ColdStep),
    time: &mut dyn FnMut(ColdStep, f64) -> f64,
) -> Result<ColdCell, String> {
    by_width!(
        km.width(),
        cold_reads_w::<N>(e, arm, size, km, plan, before, time)
    )
}

/// What a round of the cold reads is about to be (`cold_reads`): a round of
/// the control or a cold one, which the machine's churn precedes
/// (`churn_before_cold`), in the first attempt or the second.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColdStep {
    Control(u8),
    Cold(u8),
}

/// What the churn does to memory of no store's (`churn_contrast`): of
/// `rounds` rounds, those whose chase after the churn was slower than the
/// chase before it, and the median nanoseconds a step of each.
pub struct ChurnContrast {
    pub rounds: usize,
    pub slower: usize,
    pub warm_ns: f64,
    pub cold_ns: f64,
}

/// The churn held to evicting, independent of any store: a ring of the
/// harness's own memory (`CHURN_RING_LINES` lines a line apart, in a random
/// order, a chase of `CHURN_RING_STEPS` steps) walked into the caches, then
/// chased `rounds` times each after the reading core's own caches were
/// walked over, as a control round begins (`churn_before_cold`'s
/// `Control`), then `rounds` times each after the machine's churn, as a
/// cold round begins (its `Cold`), the two paired by index. A churn that evicts makes the second the slower by the sign test
/// at the pairing's level (`sign_test_holds`); one that does not reads
/// every cold cell refused, and nothing else would say so.
pub fn churn_contrast(rounds: usize) -> ChurnContrast {
    let lines = CHURN_RING_LINES;
    let mut perm: Vec<usize> = (0..lines).collect();
    let mut r = Rng::new(0xC4A5E);
    for i in (1..lines).rev() {
        perm.swap(i, r.below(i as u64 + 1) as usize);
    }
    // Eight words a line: the next index is the line's first word.
    let mut next = vec![0usize; lines * 8];
    for w in 0..lines {
        next[perm[w] * 8] = perm[(w + 1) % lines] * 8;
    }
    let chase = |next: &[usize]| -> f64 {
        let t = Instant::now();
        let mut i = 0;
        for _ in 0..CHURN_RING_STEPS {
            i = next[i];
        }
        std::hint::black_box(i);
        t.elapsed().as_nanos() as f64 / CHURN_RING_STEPS as f64
    };
    // In `cold_reads`' order: the control's rounds, then the cold ones,
    // paired by index. With a churn between every warm round and the next
    // the ring never settled into the last-level cache, its warm chase read
    // memory's price, 161 ns a step at the median of 200 runs, and the
    // test fell to 17 of 32 rounds.
    for _ in 0..2 {
        chase(&next);
    }
    let warm: Vec<f64> = (0..rounds)
        .map(|_| {
            churn_before_cold(ColdStep::Control(0));
            chase(&next)
        })
        .collect();
    let cold: Vec<f64> = (0..rounds)
        .map(|_| {
            churn_before_cold(ColdStep::Cold(0));
            chase(&next)
        })
        .collect();
    let (mut warm, mut cold) = (warm, cold);
    release_churn_buffers();
    let slower = cold.iter().zip(&warm).filter(|(c, w)| c > w).count();
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    ChurnContrast {
        rounds,
        slower,
        warm_ns: median(&mut warm),
        cold_ns: median(&mut cold),
    }
}

/// The ring `churn_contrast` chases and the steps of a chase, each from
/// the ring's first line: the same 4,096 lines every time, scattered over
/// two megabytes and 512 pages, as the gets of a store of ten thousand keys
/// are (FASTER's index and records there are 1.9 MB), and the shape
/// `examples/cold_sign.rs` counted the churn's contrast in.
pub const CHURN_RING_LINES: usize = 32_768;
pub const CHURN_RING_STEPS: usize = 4_096;

/// What every real pass hands `cold_reads`: the machine's churn before each
/// cold round, and the reading core's own caches walked over before each
/// round of the control (`flush_own_caches`), so that a control round and a
/// cold one differ in what the last-level cache holds and in nothing the
/// core holds. Without the walk the control read the lines the read-through
/// had left in the core's own cache, read first, and with no churn at all
/// the cold rounds after it read 7-13% slower in four attempts of twenty.
pub fn churn_before_cold(step: ColdStep) {
    match step {
        ColdStep::Cold(_) => churn_caches(),
        ColdStep::Control(_) => flush_own_caches(),
    }
}

/// The bytes the cold reads' buffers hold, the churn's and the calling
/// thread's own: none outside a cell.
pub fn churn_buffer_bytes() -> usize {
    let churn: usize = CHURN_BUFS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(Vec::len)
        .sum();
    churn + OWN_BUF.with(|b| b.borrow().len())
}

/// The cold reads' buffers given back, the churn's and the reading
/// thread's own, at the end of the cell that made them.
pub fn release_churn_buffers() {
    *CHURN_BUFS.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
    OWN_BUF.with(|b| *b.borrow_mut() = Vec::new());
}

thread_local! {
    /// The reading thread's buffer for `flush_own_caches`, made on its
    /// first walk and held to the cell's end.
    static OWN_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The calling core's own caches walked over by memory of no store's: a
/// buffer of twice the L2 `Machine` read (the L1 where it read none),
/// written a line at a time, twice -- what a churn does to the core, and
/// far short of the last-level cache, which the store's lines stay in.
pub fn flush_own_caches() {
    let m = crate::machine::Machine::detect();
    let size = 2 * if m.l2 > 0 { m.l2 } else { m.l1d.max(64 << 10) };
    let line = m.cache_line.max(1);
    OWN_BUF.with(|b| {
        let mut b = b.borrow_mut();
        if b.len() != size {
            *b = vec![1u8; size];
        }
        let mut x = 0u64;
        for _ in 0..2 {
            for i in (0..b.len()).step_by(line) {
                x = x.wrapping_add(b[i] as u64);
                b[i] = x as u8;
            }
        }
        std::hint::black_box(x);
    });
}

/// The cold reads' premise (`cold_reads`): their churned rounds slower
/// than the unchurned ones of the same index in `slower` of
/// `COLD_ROUNDS`, by the sign test at the pairing's level.
pub fn cold_premise_holds(slower: usize) -> bool {
    sign_test_holds(slower, COLD_ROUNDS)
}

/// The sign test at the pairing's level: `slower` of `rounds` pairs the
/// slower, more than half and past chance at `SIGN_ALPHA`.
pub fn sign_test_holds(slower: usize, rounds: usize) -> bool {
    slower * 2 > rounds && sign_p(slower, rounds) < SIGN_ALPHA
}

/// The level a pairing's sign test holds a cell at, and the cold reads'
/// premise their rounds (`cold_reads`).
pub const SIGN_ALPHA: f64 = 0.05;

/// A rate a pass taken before its phase existed did not record.
fn nan() -> f64 {
    f64::NAN
}

/// The pool to prime for a rung of `size` keys (`PRIME_BYTES_PER_KEY`),
/// and under a bound of `bound` bytes never more than an eighth of it:
/// the prime's pages are charged to the group like every other, and a
/// prime the size of the bound would reclaim the page cache the floors
/// and the store before it had warmed, which is what a bounded row
/// measures and not what the prime is for.
pub(crate) fn prime_bytes_for(size: u64, bound: Option<u64>) -> u64 {
    let pool = (size * PRIME_BYTES_PER_KEY).clamp(PRIME_MIN_BYTES, PRIME_MAX_BYTES);
    match bound {
        Some(limit) => pool.min(limit / 8),
        None => pool,
    }
}

/// Touch and free a fresh anonymous mapping of `bytes` before a store
/// opens, so the load that follows draws its fresh pages -- its tables,
/// its files' page cache -- from pages this guest still backs. A page
/// nobody has touched since it was freed costs about a microsecond where
/// the guest backs it and five to fifteen where its host has to, and
/// which price a load gets depends on how much the pass before it freed
/// and how long ago: two rows read every arm's load at the top rung at
/// a third to a half of the rows before, with every control in band,
/// because the arm before each had left a pool smaller than its
/// footprint. The pages stay fresh to the allocator -- the kernel zeroes
/// them on the load's first touch as before -- and the host's price is
/// paid here, once, where it is measured and not timed. Returns the
/// microseconds a page the touch cost, which the pass line prints: the
/// host's price for a load-sized footprint, read beside the page floor's
/// price inside the pool.
pub(crate) fn prime_fresh_pool(bytes: u64) -> Result<f64, String> {
    // SAFETY: a plain query of the system's page size.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page = usize::try_from(page).map_err(|_| "prime: no page size".to_string())?;
    let len = usize::try_from(bytes).map_err(|_| "prime: too large".to_string())?;
    let len = len.div_ceil(page) * page;
    // SAFETY: an anonymous private mapping of `len` bytes, checked below,
    // unmapped at the end of this function.
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(format!(
            "prime: mmap of {len} bytes failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let t = Instant::now();
    let populated = populate_write(ptr, len);
    if !populated {
        let p: *mut u8 = ptr.cast();
        for i in (0..len).step_by(page) {
            // SAFETY: inside the mapping; volatile so the touch is a
            // store the compiler keeps.
            unsafe { std::ptr::write_volatile(p.add(i), 1) };
        }
    }
    let secs = t.elapsed().as_secs_f64();
    // SAFETY: the mapping made above, unmapped once.
    unsafe { libc::munmap(ptr, len) };
    Ok(secs * 1e6 / (len / page) as f64)
}

/// Populate a fresh mapping's pages in one call where the kernel offers
/// it (`MADV_POPULATE_WRITE`, Linux 5.14): half the price of a fault a
/// page. False where it is not offered, and the caller touches.
#[cfg(target_os = "linux")]
fn populate_write(ptr: *mut libc::c_void, len: usize) -> bool {
    // Not in every libc crate the suite builds against; the value is the
    // kernel's (`include/uapi/asm-generic/mman-common.h`).
    const MADV_POPULATE_WRITE: libc::c_int = 23;
    // SAFETY: advice over a mapping this process holds.
    unsafe { libc::madvise(ptr, len, MADV_POPULATE_WRITE) == 0 }
}

#[cfg(not(target_os = "linux"))]
fn populate_write(_ptr: *mut libc::c_void, _len: usize) -> bool {
    false
}

/// The page floor's pages held to the run's end (`FreshPages`), except
/// where the run's process shares its bound with the passes
/// (`Mode::Shared`): there every page it holds is a page no pass may use,
/// and they are given back at once.
fn hold_floor(plan: &Plan, fresh: &mut Vec<FreshPages>, held: FreshPages) {
    if plan
        .bound
        .as_ref()
        .is_some_and(|b| b.mode() == crate::bound::Mode::Shared)
    {
        drop(held);
    } else {
        fresh.push(held);
    }
}

/// One first touch per page of a fresh anonymous mapping, timed: the
/// price this host charges for a page nobody has touched since it was
/// freed. Where the guest still backs the page it is the kernel's zeroing,
/// about a microsecond; where the guest's balloon has handed the block to
/// the host it is the host's fault and allocation, five to fifteen. Every
/// write path's fresh memory pays it -- an engine's tables and arenas,
/// the page cache's pages behind a `write` -- and which price a load gets
/// depends on how much was freed before it and how long ago, so a row's
/// loads can read at a third of the rows before with every comparator in
/// band and the other three floors within their window, which is the row
/// this floor came from. It is sampled through the row, not only at its
/// start, because the price moves within one. Pages a second, and the
/// mapping for the caller to hold.
fn page_floor() -> Result<(f64, FreshPages), String> {
    // SAFETY: a plain query of the system's page size.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page = usize::try_from(page).map_err(|_| "page floor: no page size".to_string())?;
    let len = PAGE_FLOOR_PAGES * page;
    // SAFETY: an anonymous private mapping of `len` bytes, checked below.
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(format!(
            "page floor: mmap of {len} bytes failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let ptr: *mut u8 = ptr.cast();
    let t = Instant::now();
    for i in 0..PAGE_FLOOR_PAGES {
        // SAFETY: `i * page` is inside the mapping; volatile so the touch
        // is a store the compiler keeps.
        unsafe { std::ptr::write_volatile(ptr.add(i * page), 1) };
    }
    let secs = t.elapsed().as_secs_f64();
    Ok((PAGE_FLOOR_PAGES as f64 / secs, FreshPages { ptr, len }))
}

/// `lines` lines as one cycle in a random order, each line's successor, so
/// that no prefetcher can guess the next address, every load waits for the
/// one before and a walk meets every line before it meets one again
/// (Sattolo's shuffle: a line is never swapped with itself, which is what
/// closes a cycle early).
fn chase_ring(lines: usize) -> Vec<u32> {
    let mut next: Vec<u32> = (0..lines as u32).collect();
    let mut rng = Rng::new(0xF30);
    for i in (1..lines).rev() {
        next.swap(i, (rng.next() % i as u64) as usize);
    }
    next
}

/// The random-access floor: one dependent load at a time around a
/// cycle through every cache line of the buffer (`chase_ring`), which is the shape every cost
/// this engine pays in a block table, a piece's index and a memtable
/// chain. Chases per second. It is here because the other two floors are
/// both sequential and neither sees a host whose memory latency has
/// moved: a row where the engine's rates fall and the floors do not is
/// the engine's, and telling those apart is the gate's whole job.
fn chase_floor() -> f64 {
    // Each line's successor written into the line itself.
    let mut buf: Vec<u32> = vec![0; MEM_FLOOR_BYTES / 4];
    for (at, to) in chase_ring(MEM_FLOOR_BYTES / 64).into_iter().enumerate() {
        buf[at * 16] = to;
    }
    let t = Instant::now();
    let mut at = 0usize;
    for _ in 0..MEM_FLOOR_CHASES {
        at = buf[at * 16] as usize;
    }
    let secs = t.elapsed().as_secs_f64();
    std::hint::black_box(at);
    MEM_FLOOR_CHASES as f64 / secs
}

/// LMDB needs its map sized up front. Three times the raw payload, at least
/// 8 GB: sparse until used, so generosity costs nothing.
pub fn lmdb_map_gb(size: u64, record: usize) -> usize {
    (lmdb_map_bytes(size, record).div_ceil(1 << 30) as usize).max(8)
}

/// The map LMDB is given for `size` records of `record` bytes each, key and
/// value, before it is rounded up to gigabytes and floored: three times the
/// records, for the tree's pages, its free pages and what a write
/// transaction copies.
pub fn lmdb_map_bytes(size: u64, record: usize) -> u64 {
    size * record as u64 * 3
}

/// LMDB's map for a pass's store of `shape`'s workload: the pass's own,
/// or larger where the workload's records are.
pub fn workload_map_gb(
    pass_gb: usize,
    size: u64,
    plan: &Plan,
    shape: &crate::multi::Shape,
) -> usize {
    pass_gb.max(lmdb_map_gb(size, shape_record(plan, shape)))
}

/// The bytes a record of `shape`'s store holds on average under an engine
/// of one value a key, key and value: the key of the plan's shape, or the
/// workload's own, with its four bytes of round, and the value's mean.
pub fn shape_record(plan: &Plan, shape: &crate::multi::Shape) -> usize {
    shape.keys.unwrap_or(plan.keys).key_len() + 4 + shape.mean_size() as usize
}

/// Hand back to the system what the store just dropped had freed, so the
/// next one opens in the memory a fresh process would give it. glibc keeps
/// what a thread frees in that thread's arena and returns only the top of
/// a heap, so every store a run had opened stayed resident after its drop:
/// at the full run's 10M rung the arenas held 13 GB taken from the system
/// with 1.8 GB of it in use, the store's own files had the page cache that
/// was left, and from its third rep the rung read at a tenth to a twentieth
/// of the reps before, faulting on every page. `malloc_trim(0)` took that
/// process from 12.9 GB resident to 2.1 GB.
pub fn release_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: takes and returns plain integers; releasing free pages is
    // what it is for, and it takes the allocator's own locks.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// The engine's mapped blocks counted by length through a pass, for a
/// reading of the pass's memory sampled from outside it: under
/// `SUPDB_BLOCKS_WATCH=MS` a thread of the pass's process looks at the
/// engine's mapped bytes every `MS` milliseconds and, at each new peak a
/// four-megabyte block above the last printed, and every ten looks while
/// they or the process's anonymous bytes move, prints the census by
/// length (`Db::mapped_by_length`) on stderr: `blockwatch PID ARM REP
/// MONO peak|tick`, the mapped and resident megabytes, the process's
/// anonymous ones, and the allocator's own totals (`mallinfo2`: the bytes
/// its arenas took from the system, those in use and free, and its
/// chunks mapped on their own), then each length with its count, its
/// resident megabytes and how many a pool holds idle, the most bytes
/// first. Stamped on the monotonic clock, as `scripts/groupmem.py` stamps
/// the pass's group and its mappings, which the kernel merges where two
/// lie side by side and so cannot say alone which are the engine's and
/// which the allocator's; a line is written whole before the next, so a
/// pass the bound kills leaves the last census it reached. The look is
/// an atomic load, and a line a copy of the engine's list, a `mincore` a
/// block and the allocator's totals, which take each arena's lock for a
/// walk of its bins; a pass watched this way is a probe's and not a
/// row's.
fn blocks_watch(arm: &str, rep: usize) {
    let Some(ms) = std::env::var("SUPDB_BLOCKS_WATCH")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&ms| ms > 0)
    else {
        return;
    };
    let arm = arm.to_string();
    let spawned = std::thread::Builder::new()
        .name("blockwatch".into())
        .spawn(move || {
            const STEP: usize = 4 << 20;
            let pid = std::process::id();
            let mut peak = 0usize;
            let mut last = (usize::MAX, u64::MAX);
            let mut looks = 0u64;
            loop {
                let mapped = supdb::Db::mapped_bytes();
                let at_peak = mapped >= peak + STEP;
                looks += 1;
                let due = looks.is_multiple_of(10) && {
                    let now = (mapped, anon_resident_bytes().unwrap_or(0) >> 20);
                    now != last
                };
                if at_peak || due {
                    if at_peak {
                        peak = mapped;
                    }
                    eprintln!(
                        "{}",
                        blocks_watch_line(
                            pid,
                            &arm,
                            rep,
                            if at_peak { "peak" } else { "tick" },
                            mapped,
                            &supdb::Db::mapped_by_length(),
                        )
                    );
                    last = (mapped, anon_resident_bytes().unwrap_or(0) >> 20);
                }
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
        });
    if let Err(e) = spawned {
        eprintln!("blockwatch: no thread ({e}); the pass runs unwatched");
    }
}

/// One `blockwatch` line (`blocks_watch`) from the census by length: the
/// twelve lengths of the most bytes, and the rest summed.
fn blocks_watch_line(
    pid: u32,
    arm: &str,
    rep: usize,
    why: &str,
    mapped: usize,
    census: &[(usize, usize, usize, usize)],
) -> String {
    let mb = |b: usize| b as f64 / (1u64 << 20) as f64;
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a clock read into a timespec on the stack.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    let resident: usize = census.iter().map(|e| e.2).sum();
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let heap = {
        // SAFETY: mallinfo2 reads the allocator's own totals.
        let mi = unsafe { libc::mallinfo2() };
        [mi.arena, mi.uordblks, mi.fordblks, mi.hblkhd]
    };
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let heap = [0usize; 4];
    let mut parts: Vec<String> = census
        .iter()
        .take(12)
        .map(|&(len, n, res, idle)| format!("{:.3}mb x{n} res {:.1} idle {idle}", mb(len), mb(res)))
        .collect();
    let rest = &census[census.len().min(12)..];
    if !rest.is_empty() {
        parts.push(format!(
            "rest x{} {:.1}mb res {:.1}",
            rest.iter().map(|e| e.1).sum::<usize>(),
            mb(rest.iter().map(|e| e.0 * e.1).sum()),
            mb(rest.iter().map(|e| e.2).sum())
        ));
    }
    // The jobs' arrays among them, by site: what is left of the mapped
    // bytes is the tables' blocks, the seals' copies and the pool's.
    let sites: Vec<String> = supdb::Db::mapped_by_site()
        .into_iter()
        .filter(|&(_, b)| b > 0)
        .map(|(site, b)| format!("{} {:.1}", site.replace(' ', "_"), mb(b)))
        .collect();
    parts.push(format!("sites {}", sites.join(" ")));
    format!(
        "blockwatch {pid} {arm} {rep} {}.{:09} {why} mapped_mb {:.1} resident_mb {:.1} anon_mb {} heap_mb {:.1} inuse_mb {:.1} free_mb {:.1} mmapped_mb {:.1} | {}",
        ts.tv_sec,
        ts.tv_nsec,
        mb(mapped),
        mb(resident),
        anon_resident_bytes().map_or(0, |b| b >> 20),
        mb(heap[0]),
        mb(heap[1]),
        mb(heap[2]),
        mb(heap[3]),
        parts.join(" | ")
    )
}

/// This process's anonymous resident bytes (Linux `RssAnon`): the memory
/// a bound charges that the page cache cannot give back. `resident_bytes`
/// counts the mapped segments' pages too.
pub(crate) fn anon_resident_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("RssAnon:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// This process's resident bytes, where the platform says (Linux).
pub(crate) fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: sysconf reads a constant of the system.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    Some(pages * u64::try_from(page).ok()?)
}

/// The disk a pass at `size` keys may hold at once: one arm's store with
/// what its engine keeps while it rewrites itself, a multiple of the
/// records, beside `DISK_FIXED` for the logs and files whose size is not
/// the store's. The held rewrite (`snapshot_hold`), which leaves the store
/// its snapshot keeps beside the new one, takes the larger multiple.
/// Both multiples are read off sampled runs of the default arms.
fn disk_need(plan: &Plan, size: u64) -> u64 {
    let records = size * (plan.keys.key_len() + plan.value_size) as u64;
    disk_for(records, holds_a_snapshot(plan))
}

/// `disk_need` of so many bytes of records, by whether the passes end in the
/// rewrite under a held snapshot.
pub fn disk_for(records: u64, snapshot: bool) -> u64 {
    records * if snapshot { 7 } else { 3 } + DISK_FIXED
}

const DISK_FIXED: u64 = 128 << 20;

/// The seconds of timed passes an arm's round takes at a rung, by the
/// rung's keys: a floor the short passes' minimum sets and what a key adds.
/// Read off the banked full rows of ten thousand to three million keys in
/// memory (`tests::the_time_a_run_says_it_takes_is_the_banked_rows`).
fn round_secs(size: u64) -> f64 {
    2.0 + 4.5e-5 * size as f64
}

/// What a run asks of the machine, said before it starts: the keys and
/// bytes of its largest store, the disk it needs beside what is free, and
/// about how long its timed passes take. The time is for every pass of the
/// scale with the store in memory and values of a hundred bytes, and it is
/// not the run's: a rung past memory waits on the device, longer values take
/// longer, and a round does work outside its timed passes. No banked row
/// says how much any of the three adds, so the line names them.
pub fn asks(plan: &Plan, root: &Path) -> String {
    let rungs = ladder_from(plan.bottom, plan.top);
    let top = rungs.last().copied().unwrap_or(0);
    let record = (plan.keys.key_len() + plan.value_size) as u64;
    let gb = |b: u64| format!("{:.1} GB", b as f64 / 1e9);
    let rounds = (plan.arms.len() * (plan.reps + 1 - first_rep(plan))) as f64;
    let secs: f64 = rungs.iter().map(|&z| round_secs(z) * rounds).sum();
    let memory = plan
        .bound_bytes()
        .or_else(|| Some(crate::env::capture().mem_total_kb * 1024));
    let past = memory.is_some_and(|m| top * record > m);
    format!(
        "up to {top} keys, {} of records; {} of disk{}; about {} of timed passes{}{}; the run \
         takes longer than its timed passes, by what is done between them",
        gb(top * record),
        gb(disk_need(plan, top)),
        free_bytes(root).map_or(String::new(), |f| format!(", of {} free", gb(f))),
        if secs < 5400.0 {
            format!("{:.0} minutes", (secs / 60.0).max(1.0))
        } else if secs < 172_800.0 {
            format!("{:.0} hours", secs / 3600.0)
        } else {
            format!("{:.0} days", secs / 86_400.0)
        },
        if plan.value_size > VALUE_SIZE {
            format!(
                " with values of {VALUE_SIZE} bytes, and more with these of {}",
                plan.value_size
            )
        } else {
            String::new()
        },
        if past {
            ", and more for the stores past memory; --top N stops it lower"
        } else {
            ""
        }
    )
}

/// Whether the plan's passes end in the rewrite under a held snapshot: in
/// core alone, on the store the sweep leaves, and on Linux alone, where a
/// deleted file still open is counted.
fn holds_a_snapshot(plan: &Plan) -> bool {
    plan.passes.lag && plan.bound.is_none() && cfg!(target_os = "linux")
}

/// Free bytes on the filesystem holding `dir`, or None if it cannot be read.
pub(crate) fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let mut c = Vec::with_capacity(dir.as_os_str().as_bytes().len() + 1);
    c.extend_from_slice(dir.as_os_str().as_bytes());
    c.push(0);
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr().cast(), &mut st) } != 0 {
        return None;
    }
    // Through u128 and `from` rather than `as`: the widths of these fields
    // differ between the Linux that lints this and the macOS that runs it,
    // so a cast that is redundant on one platform is narrowing on the other.
    u64::try_from(u128::from(st.f_bavail) * u128::from(st.f_frsize)).ok()
}

/// The top rung for `full` on this machine: the store of `record`-byte
/// records (key and value) at least 1.5x memory.
pub fn full_top(mem_total_kb: u64, record: usize) -> u64 {
    let need = mem_total_kb as f64 * 1024.0 * 1.5;
    (need / record as f64).ceil() as u64
}

#[cfg(test)]
mod tests {
    /// The absent reads are timed on one thread and on each count of the
    /// plan's, and on one alone in a duet.
    #[test]
    fn a_duets_absent_reads_are_one_threads() {
        assert_eq!(absent_threads(&[1, 2, 3], false), [1, 2, 3]);
        assert_eq!(absent_threads(&[2, 3], false), [1, 2, 3]);
        assert_eq!(absent_threads(&[1, 2, 3], true), [1]);
        assert_eq!(absent_threads(&[2, 3], true), [1]);
    }

    /// The store whose load no clock is on is the one FASTER's log stands
    /// whole in: a timed load pays for its own pages, on both sides.
    #[test]
    fn only_the_threads_store_has_its_log_whole_from_the_open() {
        let p = Plan::new(Scale::Quick, vec![], 10_000, 4);
        assert!(threads_sizing(&p, 10_000, 1).log_whole);
        assert!(!pass_sizing(&p, 10_000, 1, 100).log_whole);
    }

    /// The watch's line says what the census says: each of the twelve
    /// lengths of the most bytes with its count, resident megabytes and
    /// idle blocks, the rest summed, and the resident total over every
    /// length, the rest's included.
    /// After them, what of the mappings is a job's array, by site.
    #[test]
    fn a_blockwatch_line_carries_the_census() {
        let mut census: Vec<(usize, usize, usize, usize)> = (0..14)
            .map(|i| ((20 - i) << 20, 1, 1 << 20, usize::from(i == 0)))
            .collect();
        census[0].1 = 3;
        let line = super::blocks_watch_line(7, "supdb-heldpart", 2, "peak", 100 << 20, &census);
        let (head, rest) = line.split_once(" | ").unwrap();
        let w: Vec<&str> = head.split_whitespace().collect();
        assert_eq!(&w[..4], &["blockwatch", "7", "supdb-heldpart", "2"]);
        assert_eq!(w[5], "peak");
        assert_eq!(&w[6..10], &["mapped_mb", "100.0", "resident_mb", "14.0"]);
        let parts: Vec<&str> = rest.split(" | ").collect();
        assert_eq!(
            parts.len(),
            14,
            "twelve lengths, the rest and the jobs' sites: {line}"
        );
        assert_eq!(parts[0], "20.000mb x3 res 1.0 idle 1");
        assert_eq!(parts[11], "9.000mb x1 res 1.0 idle 0");
        assert_eq!(parts[12], "rest x2 15.0mb res 2.0");
        // The jobs' mappings standing by site (`Db::mapped_by_site`), the
        // process's own: none stands in this test's.
        assert!(parts[13].starts_with("sites"), "{line}");
    }

    /// A paced pass enters the row and the pairing with its rewrites and the
    /// counts around it, and one whose arm did not hold the rate without the
    /// counts, which are of reads beside fewer updates.
    #[test]
    fn a_missed_rate_leaves_its_counts_out_of_the_row_and_the_pairing() {
        let root = std::env::temp_dir().join(format!("supdb-next-missed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(Scale::Quick, vec![], 2_000, 4);
        plan.passes = Passes::parse("beside").unwrap();
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        let mut one = one_pass("supdb", &root.join("s"), 2_000, 1, &plan, &payload, None).unwrap();
        let of = |offered: Offered, took: f64, rewrites| {
            let mut got = one.beside.unwrap();
            got.updates_s = took * offered.rate as f64;
            got.rewrites = Some(rewrites);
            BesidePaced {
                offered: offered.rate,
                got,
            }
        };
        let [held, missed, _] = BESIDE_RATES;
        one.beside_paced = vec![of(held, 1.0, 3), of(missed, 0.5, 4)];
        let counts = PhaseCounts {
            read_bytes_per_op: 1.0,
            majfaults_per_op: 1.0,
            bg_read_bytes_per_op: 1.0,
            refaults_per_op: 1.0,
            read_us_per_io: Some(1.0),
            plausible: true,
            own_read: 4096,
            own_majflt: 1,
            refaults: 1,
        };
        one.phase_counts = [held.workload, missed.workload, "read"]
            .map(|w| (w.to_string(), String::new(), counts))
            .to_vec();
        let ms = pass_measurements(2_000, "supdb", Guarantee::Durable, &one);
        let row: Vec<String> = ms
            .iter()
            .map(|m| format!("{} {}", m.workload, m.quantity))
            .collect();
        let pairing: Vec<String> = one.flat().into_iter().map(|(n, _)| n).collect();
        for names in [&row, &pairing] {
            let has = |w: &str, q: &str| names.contains(&format!("{w} {q}"));
            for (q, _) in counts.each() {
                assert!(has(held.workload, q) && has("read", q), "{q}: {names:?}");
                assert!(!has(missed.workload, q), "{q}: {names:?}");
            }
        }
        for (w, n) in [(held.workload, 3.0), (missed.workload, 4.0)] {
            let of = |m: &&Measurement| m.workload == w && m.quantity == "rewrites";
            assert_eq!(ms.iter().find(of).map(|m| m.samples[0]), Some(n), "{w}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A bounded pass's start enters the row with the rest of the pass
    /// (`pass_measurements`), through the one push that refuses a quantity
    /// the gate has no direction for: a pass with all three of its start's
    /// records set comes through it, each under the audit's workload. The
    /// first roster after the room above was recorded died at this push
    /// three seconds in, behind a green gate that had never sent a bounded
    /// pass's start through it.
    #[test]
    fn a_bounded_passes_start_enters_the_row() {
        let root = std::env::temp_dir().join(format!("supdb-next-auditrow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
        plan.passes = Passes::parse("load").unwrap();
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        let mut one = one_pass("supdb", &root.join("s"), 5_000, 1, &plan, &payload, None).unwrap();
        one.bound_start_bytes = Some(1 << 20);
        one.start_process_bytes = Some(12 << 20);
        one.bound_room_above = Some(13 << 30);
        one.malloc_heaps = malloc_heaps();
        let ms = pass_measurements(5_000, "supdb", Guarantee::Durable, &one);
        for q in [
            "group_bytes",
            "process_bytes",
            "room_above_bytes",
            MALLOC_HEAPS,
        ] {
            let m = ms
                .iter()
                .find(|m| m.workload == AUDIT_WORKLOAD && m.quantity == q)
                .unwrap_or_else(|| panic!("no {q} under {AUDIT_WORKLOAD}"));
            assert_eq!(m.samples.len(), 1, "{q}");
            assert!(crate::gate::higher_is_better(q).is_some(), "{q}");
        }
        assert!(one
            .flat()
            .iter()
            .any(|(n, v)| n == "bound-start room_above_bytes" && *v == (13u64 << 30) as f64));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Where the cold point reads run, and which way they read: in core,
    /// where asked, on a machine whose last-level cache was read, and never
    /// under a bound or in a pass that leaves them out; a quantity the gate
    /// reads as better the higher. That a pass's cold reads enter its row
    /// is held by runs with nothing beside them (`tests/cold.rs`): the
    /// cell's premise is the machine's, and a test of this binary runs
    /// beside every other.
    #[test]
    fn the_cold_reads_run_in_core_where_asked_and_read_better_the_higher() {
        let mut plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
        let has = cold_cache_bytes().is_some();
        assert_eq!(cold_reads_run(&Passes::all(), &plan), has);
        assert_eq!(cold_reads_run(&Passes::paired(), &plan), has);
        assert_eq!(
            cold_reads_run(&Passes::parse("load,read-cold").unwrap(), &plan),
            has
        );
        assert!(!cold_reads_run(&Passes::parse("load,read").unwrap(), &plan));
        // A bound as a pass's spec hands it over: attached, never entered.
        plan.bound = Some(
            serde_json::from_str(
                r#"{"group":"/nonexistent","parent":"/nonexistent","limit":1073741824}"#,
            )
            .unwrap(),
        );
        assert!(!cold_reads_run(&Passes::all(), &plan));
        assert_eq!(crate::gate::higher_is_better("reads_per_s"), Some(true));
    }

    /// A pass is reported where the groups above its own began with less
    /// room than its bound, and not where they had the bound or more, no
    /// limit above at all, or no bound.
    #[test]
    fn a_pass_short_of_room_above_its_bound_is_reported() {
        let limit = Some(1u64 << 30);
        let note = super::room_note("supdb", 3_000_000, 2, Some(900 << 20), limit).unwrap();
        assert!(note.starts_with("AUDIT: the pass of supdb at 3000000 keys, rep 2,"));
        assert!(note.contains("900 MB of room") && note.contains("a bound of 1024 MB"));
        assert!(super::room_note("supdb", 1, 1, Some(0), limit).is_some());
        assert!(super::room_note("supdb", 1, 1, Some((1 << 30) - 1), limit).is_some());
        assert!(super::room_note("supdb", 1, 1, Some(1 << 30), limit).is_none());
        assert!(super::room_note("supdb", 1, 1, Some(8 << 30), limit).is_none());
        assert!(super::room_note("supdb", 1, 1, None, limit).is_none());
        assert!(super::room_note("supdb", 1, 1, Some(0), None).is_none());
    }

    use super::*;

    /// A run whose passes have processes of their own runs no warmup rep,
    /// and one whose arms share this process still does.
    #[test]
    fn the_warmup_rep_is_run_only_where_the_arms_share_the_process() {
        let mut plan = Plan::new(Scale::Ooc, vec![], 3_000_000, 4);
        assert!(plan.fresh_process);
        assert_eq!(first_rep(&plan), 1);
        plan.fresh_process = false;
        assert_eq!(first_rep(&plan), 0);
        let quick = Plan::new(Scale::Quick, vec![], 300_000, 4);
        assert_eq!(first_rep(&quick), 0);
    }

    /// The cut seam names a rep, or a rep and an arm, and nothing else.
    #[test]
    fn the_stop_seam_names_a_rep_or_an_arm_of_it() {
        assert_eq!(stop_after("10000-1"), Some((10_000, 1, None)));
        assert_eq!(
            stop_after("3000000-2-supdb-nocache"),
            Some((3_000_000, 2, Some("supdb-nocache".into())))
        );
        assert_eq!(stop_after("10000"), None);
        assert_eq!(stop_after("ten-1"), None);
        assert_eq!(stop_after(""), None);
    }

    /// Holm's step-down against hand-worked cases: it stops at the first
    /// failure even when a later p would clear its own, looser bound, and
    /// a family of one is the plain test.
    #[test]
    fn holm_holds_what_the_family_supports_and_stops_at_the_first_miss() {
        // Sorted: 0.001 against 0.05/4, 0.01 against 0.05/3, 0.03 against
        // 0.05/2 fails, so 0.04 is not reached though it clears 0.05/1.
        assert_eq!(
            holm(&[0.03, 0.001, 0.04, 0.01], 0.05),
            vec![false, true, false, true]
        );
        assert_eq!(holm(&[0.04], 0.05), vec![true]);
        assert_eq!(holm(&[0.06], 0.05), vec![false]);
        assert!(holm(&[], 0.05).is_empty());
        // Thirty-six quantities at the sign test's floor for six pairs,
        // which is what an arm against itself marks once a run: none holds.
        let p6 = sign_p(6, 6);
        assert!((p6 - 0.03125).abs() < 1e-12);
        let mut ps = vec![0.5; 36];
        ps[7] = p6;
        assert!(holm(&ps, 0.05).iter().all(|h| !h));
        // The fewest pairs that can hold one, and one fewer that cannot.
        for (m, n) in [(1, 6), (36, 11), (100, 12), (110, 13), (400, 14)] {
            assert_eq!(pairs_wanted(m), n, "{m}");
            let mut ps = vec![1.0; m];
            ps[0] = sign_p(n, n);
            assert!(holm(&ps, SIGN_ALPHA)[0]);
            ps[0] = sign_p(n - 1, n - 1);
            assert!(!holm(&ps, SIGN_ALPHA)[0]);
        }
    }

    /// A phase's mark has each count of its group under its own name.
    #[test]
    fn a_phases_mark_is_its_groups_counts() {
        let stat = BoundStat {
            rss: 1,
            cache: 2,
            shmem: 3,
            ..Default::default()
        };
        let m = PhaseMark::of("load".into(), Some(stat));
        let read = (m.rss_bytes, m.cache_bytes, m.shared_bytes);
        assert_eq!(read, (Some(1), Some(2), Some(3)));
        let m = PhaseMark::of("load".into(), None);
        assert_eq!(m.shared_bytes.or(m.rss_bytes).or(m.cache_bytes), None);
    }

    /// What a coin marks is under one in twenty at every count of pairs: none
    /// below six, two splits of sixty-four at six, and at sixteen the four at
    /// each end.
    #[test]
    fn a_coin_marks_what_its_splits_allow() {
        assert_eq!(coin_marks(5), 0.0);
        assert_eq!(coin_marks(6), 2.0 / 64.0);
        assert_eq!(coin_marks(16), 2.0 * (1.0 + 16.0 + 120.0 + 560.0) / 65536.0);
        assert!((1..60).all(|n| coin_marks(n) < SIGN_ALPHA));
    }

    /// What a pass records of itself is no quantity a pairing marks.
    #[test]
    fn a_pairings_records_are_told_from_its_quantities() {
        for q in [
            "read ops",
            "scan ops_3t",
            "load secs",
            "scan-lag secs_upd1pct",
            "load commits",
            "load-put commits",
            "prime us_per_page",
        ] {
            assert!(is_a_record(q), "{q}");
        }
        assert!(is_a_record(&format!("{AUDIT_WORKLOAD} group_bytes")));
        for q in [
            "read reads_per_s_1t",
            "load ops_per_s",
            "threads-A ops_per_s_3t",
            "load commit_p99_us",
            "count upkeep_cpu_us",
            "recover open_ms",
            "load cpu_us_per_op",
        ] {
            assert!(!is_a_record(q), "{q}");
        }
    }

    /// The guard in `Samples::push` is the whole reason a quantity cannot be
    /// recorded without a direction, so it is held to firing. Written after
    /// `store_bytes_per_byte` was added and the four places it had to be
    /// named were found by grep: the gate is the one that fails a run rather
    /// than a build, and it fails it after the measuring is done.
    #[test]
    #[should_panic(expected = "has no direction")]
    fn a_quantity_the_gate_cannot_judge_is_refused_where_it_is_recorded() {
        let mut s = Samples {
            map: BTreeMap::new(),
        };
        s.push(
            "load",
            Some(10),
            "supdb",
            Guarantee::Durable,
            ("bytes_per_fortnight", "B/f"),
            1.0,
        );
    }

    /// The premise's test is the sign test at the pairing's level: of 32
    /// rounds, 23 the slower is past chance and 22 is not (two-sided p
    /// 0.020 and 0.050), and the churn's own test reads the same rule at
    /// whatever rounds it is given.
    #[test]
    fn the_cold_premise_is_the_sign_test_at_the_pairings_level() {
        assert_eq!(COLD_ROUNDS, 32);
        assert!(cold_premise_holds(23) && !cold_premise_holds(22));
        assert!(!cold_premise_holds(16) && !cold_premise_holds(0));
        assert!(sign_test_holds(9, 9) && !sign_test_holds(5, 9));
        assert!(sign_test_holds(41, 64) && !sign_test_holds(40, 64));
    }

    /// Who ran across a window is the threads that lived across it: one
    /// that ended inside it and one that began are not counted, so a
    /// thread joined before the window whose last stretch the process's
    /// clock booked inside it is nobody's; one that ran across it is. The
    /// library's tests share a process, so the live half asks only that a
    /// spinning thread is counted.
    #[test]
    fn a_windows_others_are_the_threads_alive_at_both_ends() {
        use std::collections::BTreeMap;
        let a = OthersCpu::Threads(BTreeMap::from([(1, 100_000), (2, 5_000_000)]));
        let b = OthersCpu::Threads(BTreeMap::from([(2, 7_000_000), (3, 9_000_000)]));
        assert_eq!(others_ran(&a, &b, 123), 2_000);
        assert_eq!(
            others_ran(
                &OthersCpu::Process(1_000),
                &OthersCpu::Process(5_000),
                1_500
            ),
            2_500
        );
        // A thread that spins across a window of the caller's sleep.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let go = std::sync::Arc::new(std::sync::Barrier::new(2));
        let spin = {
            let (stop, go) = (stop.clone(), go.clone());
            std::thread::spawn(move || {
                go.wait();
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            })
        };
        go.wait();
        let mut w = Window::default();
        w.add(|| {
            std::thread::sleep(std::time::Duration::from_millis(30));
            Ok(0.0)
        })
        .unwrap();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        spin.join().unwrap();
        assert!(w.others_cpu_us > 0, "{w}");
    }

    /// The load's device bytes are split only for an engine whose writes
    /// are write calls (`Features::write_calls`): FASTER's go by libaio,
    /// which the process's count never sees, and its total stands alone.
    #[test]
    fn an_engine_that_writes_by_other_than_write_calls_gets_no_split() {
        let mut f = Features {
            durable_commit: true,
            transactions: true,
            checksums: false,
            reopen_for_write: true,
            read_your_writes: true,
            ordered_scan: true,
            write_calls: true,
        };
        assert_eq!(
            LoadBytes::of(1_712_128, Some(1_513_057), &f),
            LoadBytes {
                device: 1_712_128,
                handed: Some(1_513_057)
            }
        );
        // A platform with no count of the bytes handed has no split: none,
        // never a zero beside the device's bytes.
        assert_eq!(LoadBytes::of(1_712_128, None, &f).handed, None);
        // This platform's count is there or it is not, and is none where
        // it is not: on Linux the process's `wchar`, which a process that
        // has written anything reads above zero.
        let io = crate::env::IoCounters::read_now();
        if cfg!(target_os = "linux") {
            assert!(io.handed_bytes.is_some_and(|b| b > 0), "{io:?}");
        } else if cfg!(target_os = "macos") {
            assert_eq!(io.handed_bytes, None);
        }
        assert_eq!(io.since(&io).handed_bytes, io.handed_bytes.map(|_| 0));
        f.write_calls = false;
        assert_eq!(LoadBytes::of(33_632_256, Some(2_506), &f).handed, None);
        #[cfg(faster)]
        {
            let root =
                std::env::temp_dir().join(format!("supdb-next-nosplit-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let sizing = crate::engines::Sizing {
                keys: 1_000,
                ..crate::engines::Sizing::map(1)
            };
            let e = crate::engines::open_sized("faster", &root, &sizing).unwrap();
            assert!(!e.features().write_calls, "FASTER writes by libaio");
            drop(e);
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// A phase's CPU an operation is every thread's of the process: a thread
    /// that works beside the timed one is in it, and a phase with no
    /// operation, or one that never began, has none.
    #[test]
    fn a_phases_cpu_is_every_threads_work_inside_it() {
        let spin = |ms: u64| {
            std::thread::spawn(move || {
                let t = thread_cpu_us();
                while thread_cpu_us() - t < ms * 1_000 {
                    std::hint::spin_loop();
                }
            })
            .join()
            .unwrap()
        };
        let mut c = Counting::new(None, Path::new("."), None).unwrap();
        spin(40);
        let b = c.begin();
        spin(40);
        c.end(b, "scan", "", None, 10, 1.0);
        c.start_cpu();
        c.end(None, "load", "_3t", None, 0, 1.0);
        c.end(None, "read", "", None, 5, 1.0);
        // A phase of timed parts is what they spent together, whatever runs
        // between them, and the phase after it has none of it. Each part's
        // reading is set by hand, where the other tests of this process
        // cannot move it.
        let b = c.begin();
        c.spent(|| spin(1));
        c.cpu_in.set(Some(1 << 40));
        c.spent(|| spin(1));
        assert!(c.cpu_in.get() >= Some((1 << 40) + 1_000));
        c.cpu_in.set(Some(300));
        spin(40);
        c.end(b, "load", "", None, 100, 1.0);
        let b = c.begin();
        c.spent(|| ());
        c.end(b, COLD_WORKLOAD, "", None, 5, 1.0);
        let b = c.begin();
        c.end(b, BESIDE_WORKLOAD, "", None, 5, 1.0);
        let b = c.begin();
        spin(40);
        c.end(b, "multi", "", None, 10, 1.0);
        let named: Vec<_> = c.cpu.iter().map(|(w, s, _)| (&w[..], &s[..])).collect();
        assert_eq!(named, [("scan", ""), ("load", ""), ("multi", "")]);
        // Forty milliseconds over ten operations, beside whatever the other
        // tests of this process did meanwhile.
        for i in [0, 2] {
            assert!(c.cpu[i].2 >= 4_000.0, "{:?}", c.cpu);
        }
        assert_eq!(c.cpu[1].2, 3.0);
    }

    /// A row names an arm of the roster its bound has no room for, with why,
    /// and one it has room for not at all.
    #[test]
    fn a_row_names_the_arm_its_bound_has_no_room_for() {
        let named = |limit: u64, arms: &[&str]| {
            let arms = arms.iter().map(|a| a.to_string()).collect();
            let mut plan = Plan::new(Scale::Ooc, arms, 3_000_000, 4);
            plan.bottom = 3_000_000;
            let none = PathBuf::new();
            let bound = serde_json::json!({
                "group": none, "parent": none, "limit": limit, "v2": true,
            });
            plan.bound = Some(serde_json::from_value(bound).unwrap());
            let out = left_out(&plan);
            let of = |o: &(String, String)| o.0 == "faster" && o.1.contains("beside its index");
            out.iter().filter(|o| of(o)).count()
        };
        let there = usize::from(engines::ARMS.contains(&"faster"));
        assert_eq!(named(256 << 20, &["supdb"]), there);
        assert_eq!(named(5 << 30, &["supdb"]), 0);
        assert_eq!(named(256 << 20, &["supdb", "faster"]), 0, "it is run");
    }

    /// Whose a kill in the memory pass is, under a limit and under none: the
    /// rule `tests/resume.rs` makes the kill for, held on every host, those
    /// with no cgroup v1 to make a limit in among them.
    #[test]
    fn a_kill_in_the_memory_pass_is_that_passes_under_a_limit_alone() {
        let kill = |memory: bool| -> Kill {
            serde_json::from_value(serde_json::json!({
                "arm": "supdb", "size": 10_000, "rep": 1, "utc": "",
                "after_phase": "load", "retaken": false, "memory": memory,
            }))
            .unwrap()
        };
        let kills = [kill(false), kill(true)];
        let plan = Plan::new(Scale::Quick, vec!["supdb".into()], 10_000, 4);
        let of = |limit: Option<u64>| {
            let mut machine = crate::env::capture();
            machine.mem_limit_bytes = limit;
            let s = Samples::new();
            let row = row_of("", "", "", &machine, &plan, &s, &kills, &[], &[], &[], &[]);
            let memory = |k: &[Kill]| k.iter().map(|k| k.memory).collect::<Vec<_>>();
            (memory(&row.killed), memory(&row.memory_killed))
        };
        assert_eq!(of(Some(256 << 20)), (vec![false], vec![true]));
        assert_eq!(of(None), (vec![false, true], vec![]));
    }

    /// What a pass had no value for comes back with it from the run's
    /// ledger, for the row of the run that resumed it.
    #[test]
    fn a_replayed_pass_brings_back_what_it_left_out() {
        let out = std::env::temp_dir().join(format!("supdb-bench-replayed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let plan = Plan::new(Scale::Quick, vec!["supdb".into()], 10_000, 4);
        let head = Head {
            utc: "20260101T000000Z".into(),
            sha: "0123456789abcdef".into(),
            rustc: "rustc".into(),
            build: build().to_string(),
            machine: crate::env::capture(),
            plan,
            resumptions: vec![],
        };
        let l = Ledger::create(&out, &head).unwrap();
        let why = vec![("supdb".to_string(), "a cell: why".to_string())];
        l.write_left(10_000, 1, "supdb", &why).unwrap();
        l.write_pass(10_000, 1, "supdb", &[]).unwrap();
        let mut left = Vec::new();
        replay_arm(
            &l,
            10_000,
            1,
            "supdb",
            &mut Samples::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            &mut Vec::new(),
            &mut left,
        )
        .unwrap();
        assert_eq!(left, why);
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn a_row_is_of_its_plans_keys_and_its_build() {
        let machine = crate::env::capture();
        for keys in [KeyShape::Numbered, KeyShape::Ids] {
            let mut plan = Plan::new(Scale::Quick, vec!["supdb".into()], 10_000, 4);
            plan.keys = keys;
            // Either way of running a pass, each with one of the shapes.
            plan.fresh_process = keys == KeyShape::Ids;
            let row = row_of(
                "20260101T000000Z",
                "0123456789abcdef",
                "rustc",
                &machine,
                &plan,
                &Samples::new(),
                &[],
                &[],
                &[],
                &[("supdb".into(), "a cell: why".into())],
                &[],
            );
            assert_eq!(row.keys, keys);
            assert_eq!(row.fresh_process, Some(keys == KeyShape::Ids));
            let left = row.left_out.iter().filter(|l| l.1 == "a cell: why");
            assert_eq!(left.count(), 1, "what the passes left out is the row's");
            assert_eq!(row.class().ends_with("/kids"), keys == KeyShape::Ids);
            // And of the binary's build, which `build.rs` stamps.
            assert!(
                row.build
                    .starts_with(&format!("supdb features: {}; rustflags:", features())),
                "{}",
                row.build
            );
            assert_eq!(row.build, build());
            // And of what a commit of it holds.
            assert_eq!(row.commits.load, plan.batch as u64);
            assert_eq!(row.commits.mix, MIX_BATCH as u64);
        }
    }

    /// A row of the first version's arms says which library it opened, and
    /// a row without them is of this binary alone.
    #[test]
    fn a_row_of_the_first_version_carries_its_librarys_stamp() {
        let arms = |a: &[&str]| -> Vec<String> { a.iter().map(|s| s.to_string()).collect() };
        assert_eq!(build_of(&arms(&["supdb", "lmdb"])).unwrap(), build());
        for first in crate::cells::FIRST {
            match (build_of(&arms(&["supdb", first])), crate::v0::stamp()) {
                (Ok(b), Ok(s)) => {
                    assert_eq!(b, format!("{}; the first version: {s}", build()));
                    assert!(!s.is_empty());
                }
                // Where its library is not built, no row of it is begun.
                (b, s) => assert_eq!(b.unwrap_err(), s.unwrap_err()),
            }
        }
    }

    #[test]
    fn every_quantity_the_runner_records_has_a_direction() {
        for q in [
            "ops_per_s",
            "device_bytes_per_byte",
            "bytes_on_disk_per_byte",
            "reads_per_s",
            "p99_us",
            "entries_per_s",
            "bytes_per_s",
            "commit_p99_us",
            "appended_per_record",
            "sst_levels",
            "sst_files_below_l0",
            "block_cache_bytes",
            "store_to_bound",
            "ops_div",
            MALLOC_HEAPS,
            "load_stall_us",
            "shuffled_stall_us",
            "write_buffer_bytes",
            "memtable_entries",
            "load_seal_in_flight",
            "shuffled_merge_in_flight",
            "shuffled_settle_us",
            "load_running_compactions",
            "shuffled_running_flushes",
            "load_pending_compaction_bytes",
            "load_stalls_l0_delays",
            "shuffled_stalls_memtable_stops",
            "read_seal_in_flight",
            "ops",
            "ops_3t",
            "ops_upd10pct",
            "ops_lag10pct",
            "commits",
            "reads",
            "rewrites",
            "cpu_us_per_op",
            "cpu_us_per_op_3t",
            "cpu_us_per_op_lag10pct",
        ] {
            assert!(gate::higher_is_better(q).is_some(), "{q}");
        }
        let b = Beside {
            updates: 0,
            device_bpb: None,
            rewrites: Some(1),
            reads: 1,
            commits: 1,
            reads_s: 1.0,
            read_p50_us: 1.0,
            read_p99_us: 1.0,
            read_p999_us: 1.0,
            commit_p99_us: 1.0,
            commit_p999_us: 1.0,
            updates_s: 1.0,
            secs: 1.0,
            own: None,
        };
        for (q, _) in b.quantities() {
            assert!(gate::higher_is_better(q).is_some(), "{q}");
        }
    }

    #[test]
    fn shares_sum_to_the_work_and_differ_by_at_most_one() {
        for (ops, threads) in [
            (10_000u64, 4usize),
            (10_001, 4),
            (7, 4),
            (3, 4),
            (1, 2),
            (0, 2),
        ] {
            let shares: Vec<u64> = (0..threads).map(|i| share(ops, threads, i)).collect();
            assert_eq!(
                shares.iter().sum::<u64>(),
                ops,
                "{ops} over {threads}: {shares:?}"
            );
            let lo = shares.iter().min().unwrap();
            let hi = shares.iter().max().unwrap();
            assert!(hi - lo <= 1, "{ops} over {threads}: {shares:?}");
        }
    }

    /// Two, doubling, and one fewer than the cores; none on two cores.
    #[test]
    fn the_thread_counts_stop_one_short_of_the_cores() {
        assert_eq!(thread_counts(4), vec![2, 3]);
        assert_eq!(thread_counts(8), vec![2, 4, 7]);
        assert_eq!(thread_counts(16), vec![2, 4, 8, 15]);
        assert_eq!(thread_counts(3), vec![2]);
        assert_eq!(thread_counts(2), Vec::<usize>::new());
        assert_eq!(thread_counts(1), Vec::<usize>::new());
    }

    #[test]
    fn a_threaded_quantity_names_its_count_and_nothing_else_does() {
        assert_eq!(threaded_quantity("reads_per_s", 4), "reads_per_s_4t");
        assert_eq!(threads_of("reads_per_s_4t"), Some(4));
        assert_eq!(threads_of("entries_per_s_2t"), Some(2));
        assert_eq!(threads_of("reads_per_s"), None);
        assert_eq!(threads_of("entries_per_s"), None);
        assert_eq!(threads_of("p99_us"), None);
        assert_eq!(threads_of("ops_per_s_2t"), Some(2));
        assert_eq!(threads_of("ops_per_s"), None);
    }

    /// Every engine's threaded readers read the store the writer loaded:
    /// each key's one value, every entry of every scan, on two threads.
    /// What it pins is the handle each adapter hands a thread -- supdb's
    /// under `Latest` after the load's last commit, on the durable arm
    /// and on the ingest arm whose keys took the ordered path, and on the
    /// arm whose handles read the partitions through their ordered
    /// indexes, where a key the index placed wrongly would read short and
    /// whose handles' counts must reach the store's counters from the
    /// threads that drop them; LMDB's transaction begun on the thread
    /// after the writes; RocksDB's
    /// shared handle -- since a reader over the wrong state would post a
    /// throughput like any other, and the runner's own check would be
    /// the first to say so, after the load it had paid for.
    #[test]
    fn threaded_readers_read_the_loaded_store() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-threaded-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let plan = Plan::new(Scale::Quick, vec![], 10_000, 4);
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        for arm in [
            "supdb",
            "supdb-ingest",
            "supdb-nocacheordread",
            "supdb-nocachezpages",
            "lmdb",
            "rocksdb-tuned",
        ] {
            // The arm that reads from the second form is given a store with
            // a partition over the floor, which has a form file to read from.
            let size = if arm == "supdb-nocachezpages" {
                30_000u64
            } else {
                2_000
            };
            let dir = root.join(arm);
            std::fs::create_dir_all(&dir).unwrap();
            let mut e = engines::open(arm, &dir, 1).unwrap();
            load(e.as_mut(), size, &plan, &payload, Batch::flush, |i| i).unwrap();
            // Asked before the reads, as the runner's pass asks it: supdb
            // answers once the load's segment has landed, and a read before
            // that is of the table, which no form or index serves.
            e.memtable_entries();
            // The threads' own counters are Linux's `/proc` files, read by
            // the runner only for a bounded pass, whose bound is a
            // cgroup's; elsewhere the pass counts nothing, as the runner's
            // passes there do.
            let count = cfg!(target_os = "linux");
            let got = threaded(
                e.as_ref(),
                "read",
                2,
                size,
                size,
                &KeyMap::numbered(),
                1,
                Op::Get,
                count,
                0.0,
            )
            .unwrap();
            assert_eq!(
                got.bytes,
                size * plan.value_size as u64,
                "{arm}: point reads"
            );
            assert!(got.secs > 0.0, "{arm}: a pass took no time");
            // In core, the threads' own device reads and major faults
            // over a store just written are nothing or next to it.
            assert!(got.own.0 < 1 << 20, "{arm}: {} device bytes", got.own.0);
            // The arm that reads through the ordered index counts what its
            // threads' handles answered, handed to the store as each
            // thread drops its handle at the end of the pass, so the
            // counters read after a pass carry the whole of it. The other
            // supdb arms report none, and the comparators no counters.
            let handles_read = e
                .counters()
                .iter()
                .find(|(n, _)| *n == "ord_point_reads_threads")
                .map(|(_, v)| *v);
            match arm {
                "supdb-nocacheordread" => assert_eq!(
                    handles_read,
                    Some(size as f64),
                    "{arm}: the threads' reads reach the counters"
                ),
                "supdb" | "supdb-ingest" | "supdb-nocachezpages" => {
                    assert_eq!(handles_read, Some(0.0), "{arm}")
                }
                _ => assert_eq!(handles_read, None, "{arm}"),
            }
            // The arm that forces the second form reads the threads' keys
            // from the form files its load's sync made, and the count of
            // them is in the store's after the threads' handles are gone.
            let from_form_files = e
                .counters()
                .iter()
                .find(|(n, _)| *n == "zpage_reads")
                .map(|(_, v)| *v);
            match arm {
                "supdb-nocachezpages" => assert_eq!(
                    from_form_files,
                    Some(size as f64),
                    "{arm}: the threads' reads are answered from the form files"
                ),
                "supdb" | "supdb-ingest" | "supdb-nocacheordread" => {
                    assert_eq!(from_form_files, Some(0.0), "{arm}")
                }
                _ => assert_eq!(from_form_files, None, "{arm}"),
            }
            let scans = size / plan.scan_len as u64;
            let got = threaded(
                e.as_ref(),
                "scan",
                2,
                scans,
                size - plan.scan_len as u64,
                &KeyMap::numbered(),
                2,
                Op::Range(plan.scan_len),
                false,
                0.0,
            )
            .unwrap();
            assert_eq!(
                got.bytes,
                scans * (plan.scan_len * plan.value_size) as u64,
                "{arm}: scans"
            );
            assert_eq!(got.own, (0, 0), "{arm}: counted without being asked");
            drop(e);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The refusal of a forced arm whose second form is not in use, held to
    /// inputs that are known red -- nothing covered, a partition left raw
    /// for what it holds beside the covered ones, no read answered from a
    /// form file after the reads, an arm that does not force the form and
    /// has read from one -- and to the ones that are green: every
    /// partition covered, a sliver under the floor beside the covered
    /// ones, an arm that reads from none, and an engine with no such form.
    #[test]
    fn a_forced_form_that_is_not_in_use_is_refused() {
        // A store settled has a file for each of its form files.
        let z = |forced, reads, partitions, form_files, small| {
            Some(ZState {
                forced,
                reads,
                partitions,
                form_files,
                small,
                files: form_files,
                ..ZState::default()
            })
        };
        let run = |stage, state| zpages_refusal("supdb-nocachezpages", 1_000, stage, state);
        assert!(run(ZStage::Loaded, z(true, 0, 18, 18, 0)).is_ok());
        assert!(
            run(ZStage::Loaded, z(true, 0, 18, 17, 1)).is_ok(),
            "a sliver under the floor is the engine's own decision"
        );
        assert!(run(ZStage::Read, z(true, 10, 18, 18, 0)).is_ok());
        assert!(run(ZStage::Read, z(false, 0, 18, 0, 0)).is_ok());
        assert!(run(ZStage::Loaded, z(false, 0, 18, 0, 0)).is_ok());
        // The controller's arm: nothing promised of the form at any stage,
        // reads through it or none, form files or none; a form file out of
        // service is refused as a broken store.
        let auto = |reads, form_files, damaged| {
            Some(ZState {
                auto: true,
                reads,
                partitions: 18,
                form_files,
                files: form_files,
                damaged,
                ..ZState::default()
            })
        };
        for stage in [ZStage::Loaded, ZStage::Read, ZStage::Shuffled] {
            assert!(run(stage, auto(0, 0, 0)).is_ok());
            assert!(run(stage, auto(0, 18, 0)).is_ok());
            assert!(run(stage, auto(10, 18, 0)).is_ok());
            assert!(run(stage, auto(10, 5, 0)).is_ok());
            let broken = run(stage, auto(10, 18, 1)).unwrap_err();
            assert!(
                broken.contains("the controller's") && broken.contains("1 of 18"),
                "{broken}"
            );
        }
        assert!(run(ZStage::Loaded, None).is_ok(), "an engine with no form");
        assert!(run(ZStage::Read, None).is_ok());
        // The second store, after the shuffled load, is held to the first's
        // coverage rules.
        assert!(run(ZStage::Shuffled, z(true, 0, 12, 12, 0)).is_ok());
        assert!(run(ZStage::Shuffled, z(true, 0, 12, 11, 1)).is_ok());
        assert!(run(ZStage::Shuffled, z(false, 0, 12, 0, 0)).is_ok());

        let red = |stage, state| run(stage, state).unwrap_err();
        let none = red(ZStage::Loaded, z(true, 0, 18, 0, 0));
        assert!(none.contains("none of 18 partitions"), "{none}");
        assert!(none.contains("after the load"), "{none}");
        let under = red(ZStage::Loaded, z(true, 0, 1, 0, 1));
        assert!(under.contains("raise the key count"), "{under}");
        let part = red(ZStage::Loaded, z(true, 0, 18, 17, 0));
        assert!(part.contains("17 of 18"), "{part}");
        let part = red(ZStage::Loaded, z(true, 0, 18, 16, 1));
        assert!(part.contains("16 of 18"), "{part}");
        let silent = red(ZStage::Read, z(true, 0, 18, 18, 0));
        assert!(silent.contains("no point read"), "{silent}");
        let leaked = red(ZStage::Read, z(false, 3, 18, 0, 0));
        assert!(leaked.contains("3 point reads"), "{leaked}");
        assert!(none.starts_with("supdb-nocachezpages at 1000: "), "{none}");
        // The shuffled store, by the same rules and in its own words.
        let none = red(ZStage::Shuffled, z(true, 0, 12, 0, 0));
        assert!(
            none.contains("none of 12 partitions") && none.contains("after the shuffled load"),
            "{none}"
        );
        let part = red(ZStage::Shuffled, z(true, 0, 12, 9, 1));
        assert!(
            part.contains("9 of 12") && part.contains("after the shuffled load"),
            "{part}"
        );
        // The directory: one file for each form file and no other file named
        // for the form, at both loads. A leftover is disk the row counts.
        for stage in [ZStage::Loaded, ZStage::Shuffled] {
            let mut left = z(true, 0, 18, 18, 0).unwrap();
            left.files = 19;
            let why = red(stage, Some(left));
            assert!(
                why.contains("19 form files") && why.contains("18 live form files"),
                "{why}"
            );
            let mut temp = z(true, 0, 18, 18, 0).unwrap();
            temp.stray = 1;
            let why = red(stage, Some(temp));
            assert!(why.contains("1 other files"), "{why}");
            let mut lost = z(true, 0, 18, 18, 0).unwrap();
            lost.files = 17;
            assert!(red(stage, Some(lost)).contains("17 form files"));
        }
        // An unforced arm has none, and its directory is nobody's to ask.
        let mut unforced = z(false, 0, 18, 0, 0).unwrap();
        unforced.files = 3;
        assert!(run(ZStage::Loaded, Some(unforced)).is_ok());
    }

    /// A form file out of service and reads that went to the raw form are what
    /// the arm's pre-registration stops a pairing for, and a pass that has
    /// served one read from a form file has not earned the form's name with
    /// them: the share is the registered hundredth of the reads, counted
    /// with the raw ones, and it is held at its edge.
    #[test]
    fn a_forced_form_with_a_form_file_out_of_service_or_reads_gone_raw_is_refused() {
        let covered = ZState {
            forced: true,
            partitions: 18,
            form_files: 18,
            files: 18,
            ..ZState::default()
        };
        let run = |stage, z: ZState| zpages_refusal("supdb-nocachezpages", 1_000, stage, Some(z));
        // At the edge: a hundredth of the reads exactly is the allowance.
        let reads = |reads, raw| ZState {
            reads,
            raw,
            ..covered
        };
        assert!(run(ZStage::Read, reads(990, 10)).is_ok());
        assert!(run(ZStage::Read, reads(1_000, 0)).is_ok());
        let over = run(ZStage::Read, reads(989, 11)).unwrap_err();
        assert!(over.contains("11 of 1000"), "{over}");
        let mostly_raw = run(ZStage::Read, reads(1, 99)).unwrap_err();
        assert!(mostly_raw.contains("99 of 100"), "{mostly_raw}");
        // The share is of the forced arm's reads: an unforced arm's raw reads
        // are all of them.
        let unforced = ZState {
            forced: false,
            raw: 1_000,
            ..ZState::default()
        };
        assert!(run(ZStage::Read, unforced).is_ok());
        // A form file out of service is refused at every stage, however few
        // reads it cost.
        for stage in [ZStage::Loaded, ZStage::Read, ZStage::Shuffled] {
            let out = ZState {
                damaged: 1,
                reads: 1_000_000,
                ..covered
            };
            let why = run(stage, out).unwrap_err();
            assert!(
                why.contains("1 of 18 form files are out of service") && why.contains(stage.when()),
                "{stage:?}: {why}"
            );
            let sound = ZState {
                reads: 10,
                ..covered
            };
            assert!(run(stage, sound).is_ok(), "{stage:?}");
        }
    }

    /// An engine that holds nothing, answers as one that holds every key asked
    /// for would, `short` bytes less, and says what it is told of its second
    /// form: the pass's phases asked of something that can lie, since a real
    /// engine's form is never in the state a refusal is for.
    struct Telling {
        z: Option<ZState>,
        gets: u64,
        short: usize,
    }

    impl Engine for Telling {
        fn name(&self) -> &'static str {
            "telling"
        }
        fn features(&self) -> engines::Features {
            engines::Features {
                durable_commit: true,
                transactions: false,
                checksums: false,
                reopen_for_write: false,
                read_your_writes: true,
                ordered_scan: true,
                write_calls: true,
            }
        }
        fn write_batch(&mut self, _: &[(&[u8], &[u8])]) -> engines::Res<()> {
            Ok(())
        }
        fn get(&mut self, _: &[u8]) -> engines::Res<usize> {
            self.gets += 1;
            Ok(crate::run::VALUE_SIZE - self.short)
        }
        fn range(&mut self, _: &[u8], n: usize) -> engines::Res<usize> {
            Ok(n * crate::run::VALUE_SIZE - self.short)
        }
        fn sync(&mut self) -> engines::Res<()> {
            Ok(())
        }
        fn size_bytes(&self) -> u64 {
            0
        }
        fn thread_reader(&self) -> engines::Res<engines::ReaderOpener> {
            Err("no reader".into())
        }
        fn zpages_state(&self) -> Option<ZState> {
            self.z
        }
    }

    /// The point-read phase asks, after the reads, whether a forced arm read
    /// through its form -- the call site of the refusal that no real arm
    /// reaches red, because a real forced arm reads through its form files.
    #[test]
    fn the_read_phase_asks_whether_a_forced_arm_read_through_its_form() {
        let mut counting = Counting::new(None, Path::new("."), None).unwrap();
        let covered = ZState {
            forced: true,
            reads: 50,
            partitions: 3,
            form_files: 3,
            ..ZState::default()
        };
        let mut phase = |z: Option<ZState>| {
            let mut e = Telling {
                z,
                gets: 0,
                short: 0,
            };
            let r = read_phase(
                &mut e,
                "supdb-nocachezpages",
                1_000,
                &KeyMap::numbered(),
                50,
                0.0,
                VALUE_SIZE,
                &mut counting,
            );
            // The reads were made whatever the answer: it is asked after.
            assert_eq!(e.gets, 50);
            r
        };
        assert!(phase(Some(covered)).unwrap().1 >= 0.0);
        assert!(
            phase(None).is_ok(),
            "an engine with no form is asked nothing"
        );
        let silent = phase(Some(ZState {
            reads: 0,
            ..covered
        }))
        .unwrap_err();
        assert!(silent.contains("no point read"), "{silent}");
        let raw = phase(Some(ZState {
            raw: 500,
            ..covered
        }))
        .unwrap_err();
        assert!(raw.contains("went to the raw form"), "{raw}");
        let out = phase(Some(ZState {
            damaged: 1,
            ..covered
        }))
        .unwrap_err();
        assert!(out.contains("out of service"), "{out}");
        let leaked = phase(Some(ZState {
            forced: false,
            ..covered
        }))
        .unwrap_err();
        assert!(leaked.contains("not forced"), "{leaked}");
    }

    /// A rate's window holds no clock read but the pass's own start,
    /// however many reads it makes, and the pass that times each read reads
    /// the clock at each and is counted under a workload of its own: a rate
    /// with a clock in its loop is the clock's as much as the store's.
    #[test]
    fn the_read_rates_window_reads_no_clock_beside_a_get() {
        let km = KeyMap::numbered();
        let mut counting = Counting::new(None, Path::new("."), None).unwrap();
        let mut e = Telling {
            z: None,
            gets: 0,
            short: 0,
        };
        let clocks = || CLOCK_READS.with(|c| c.get());
        let c0 = clocks();
        let (made, _) = read_phase(
            &mut e,
            "telling",
            1_000,
            &km,
            500,
            0.0,
            VALUE_SIZE,
            &mut counting,
        )
        .unwrap();
        assert_eq!((made, e.gets), (500, 500));
        assert_eq!(clocks() - c0, 1, "the pass's start alone");
        let c0 = clocks();
        read_latency(
            &mut e,
            "telling",
            1_000,
            &km,
            500,
            0.0,
            VALUE_SIZE,
            &mut counting,
        )
        .unwrap();
        assert_eq!(e.gets, 1_000, "as many reads again, each timed");
        assert_eq!(clocks() - c0, 501, "the start and one a read");
        // Never more than the tail needs, whatever the rate's count.
        read_latency(
            &mut e,
            "telling",
            1_000,
            &km,
            LATENCY_READS + 1,
            0.0,
            VALUE_SIZE,
            &mut counting,
        )
        .unwrap();
        assert_eq!(e.gets, 1_000 + LATENCY_READS);
        let named: Vec<(&str, &str, u64)> = counting
            .ops
            .iter()
            .map(|(w, s, n)| (w.as_str(), s.as_str(), *n))
            .collect();
        assert_eq!(
            named,
            [
                ("read", "_1t", 500),
                (READ_LATENCY, "", 500),
                (READ_LATENCY, "", LATENCY_READS)
            ]
        );
        assert_eq!(latency_phase("read"), READ_LATENCY);
    }

    /// An engine that records, at each read, the key and how many times the
    /// thread has met the duet's other side, begun to count a phase's CPU and
    /// read the clock. The first `lies` reads hand back a byte too few.
    struct Paced {
        reads: Vec<([u8; 16], [u64; 3])>,
        lies: usize,
    }

    impl Paced {
        fn at() -> [u64; 3] {
            [
                crate::duet::met(),
                CPU_STARTS.with(|c| c.get()),
                CLOCK_READS.with(|c| c.get()),
            ]
        }
    }

    impl Engine for Paced {
        fn name(&self) -> &'static str {
            "paced"
        }
        fn features(&self) -> engines::Features {
            rewriting(0, false).features()
        }
        fn write_batch(&mut self, _: &[(&[u8], &[u8])]) -> engines::Res<()> {
            Ok(())
        }
        fn get(&mut self, key: &[u8]) -> engines::Res<usize> {
            self.reads.push((key.try_into().unwrap(), Paced::at()));
            Ok(VALUE_SIZE - usize::from(self.reads.len() <= self.lies))
        }
        fn range(&mut self, _: &[u8], _: usize) -> engines::Res<usize> {
            Ok(0)
        }
        fn sync(&mut self) -> engines::Res<()> {
            Ok(())
        }
        fn size_bytes(&self) -> u64 {
            0
        }
        fn thread_reader(&self) -> engines::Res<engines::ReaderOpener> {
            Err("no reader".into())
        }
    }

    /// Each side of a duet reads as many keys as the pass does, `READ_LEAD` at
    /// least, of a draw of their own, once it has met the other and before it
    /// counts its CPU and starts its clock, with no meeting between; the pass's
    /// own reads, its count and its operations are those of a process alone,
    /// which makes no others. A read ahead of the clock that answers short is
    /// refused.
    #[test]
    fn a_duets_sides_read_their_stores_ahead_of_the_read_pass() {
        let page = crate::duet::tests::page("lead");
        let pass = |side: Option<usize>, reads: u64, lies: usize| {
            if let Some(side) = side {
                crate::duet::thread_is(&page, side);
            }
            let from = Paced::at();
            let mut counting = Counting::new(None, Path::new("."), None).unwrap();
            let mut e = Paced {
                reads: Vec::new(),
                lies,
            };
            let got = read_phase(
                &mut e,
                "paced",
                1_000,
                &KeyMap::numbered(),
                reads,
                0.0,
                VALUE_SIZE,
                &mut counting,
            );
            for (_, at) in &mut e.reads {
                *at = std::array::from_fn(|i| at[i] - from[i]);
            }
            (got.map(|(made, _)| made), e.reads, counting.ops)
        };
        let sides = |reads, lies| {
            std::thread::scope(|s| {
                let pass = &pass;
                [0, 1]
                    .map(|side| s.spawn(move || pass(Some(side), reads, lies)))
                    .map(|t| t.join().unwrap())
            })
        };
        for (reads, ahead) in [(500, READ_LEAD), (READ_LEAD + 1, READ_LEAD + 1)] {
            let (made, alone, _) = pass(None, reads, 0);
            assert_eq!((made, alone.len() as u64), (Ok(reads), reads));
            assert!(alone.iter().all(|(_, at)| *at == [0, 1, 1]));
            for (made, all, ops) in sides(reads, 0) {
                // The side that is done first reads on until the other is.
                let made = made.unwrap();
                assert!(made >= reads);
                assert_eq!(all.len() as u64, ahead + made);
                let (lead, timed) = all.split_at(ahead as usize);
                let odd =
                    |of: &[([u8; 16], [u64; 3])], at| of.iter().map(|(_, a)| *a).find(|a| *a != at);
                assert_eq!(odd(lead, [1, 0, 0]), None);
                assert_eq!(odd(timed, [1, 1, 1]), None);
                let same =
                    |of: &[([u8; 16], [u64; 3])]| of.iter().zip(&alone).all(|(a, b)| a.0 == b.0);
                assert!(same(timed), "the pass's own keys");
                assert!(!same(lead), "the pass's keys ahead of it");
                assert_eq!(ops, [("read".to_string(), ONE_THREAD.to_string(), made)]);
            }
        }
        for (made, all, _) in sides(500, 1) {
            let why = made.unwrap_err();
            assert!(why.contains("read's lead read back"), "{why}");
            assert_eq!(all.len() as u64, READ_LEAD, "timed over a store that lied");
        }
    }

    /// The passes on one thread -- the reads, the timed reads, the scans and
    /// the scans after each burst -- hold what the engine handed back to what
    /// the store holds, a store smaller than a scan included, and post no rate
    /// for one that hands back less: a scan an entry short is a faster scan.
    #[test]
    fn a_one_thread_pass_refuses_an_engine_that_answers_short() {
        let mut plan = Plan::new(Scale::Quick, vec![], 1_000, 4);
        plan.min_pass_secs = 0.0;
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        let km = KeyMap::numbered();
        let mut counting = Counting::new(None, Path::new("."), None).unwrap();
        for (short, size) in [(0, 1_000), (1, 1_000), (100, 1_000)] {
            let mut e = Telling {
                z: None,
                gets: 0,
                short,
            };
            let refused = |pass: &str, got: Result<(), String>| {
                if short == 0 {
                    return got.unwrap();
                }
                let why = got.unwrap_err();
                assert!(
                    why.contains(pass) && why.contains("the store holds"),
                    "{why}"
                );
            };
            let (c, v) = (&mut counting, plan.value_size);
            let got = read_phase(&mut e, "telling", size, &km, 50, 0.0, v, c);
            refused("read ", got.map(|_| ()));
            let got = read_latency(&mut e, "telling", size, &km, 50, 0.0, v, c);
            refused("read-latency ", got.map(|_| ()));
            let mut g = KeyGen::new(KeyDist::Uniform, size, SCAN_SEED);
            let mut us = Vec::new();
            let got = scan_phase(
                &mut e, "telling", size, &km, &mut g, 20, &plan, c, false, &mut us,
            );
            refused("scan ", got.map(|_| ()));
            let (mut scans, mut bursts) = (Vec::new(), Vec::new());
            let got = lag_sweep(
                &mut e,
                "telling",
                Path::new("."),
                size,
                20,
                size - plan.scan_len as u64,
                &plan,
                &payload,
                c,
                &mut scans,
                &mut bursts,
                false,
                &mut Wrote::new(size, &payload),
            );
            refused("scan-lag_upd0pct ", got.map(|_| ()));
            assert_eq!(scans.is_empty(), short > 0, "no rate for a wrong answer");
        }
        assert_eq!(scan_bytes(&plan, 1_000), 100 * 100);
        assert_eq!(
            scan_bytes(&plan, 40),
            40 * 100,
            "the whole of a small store"
        );
        // More than the store holds is another store's answer as much as less.
        assert!(answered("a", 1, "scan-mixed", 101, 100).is_err());
        assert!(answered("a", 1, "scan-mixed", 100, 100).is_ok());
    }

    /// The bursts of the lag sweep write the share of the keys their points
    /// name, no key twice, and between them every key of the store.
    #[test]
    fn the_lag_sweeps_bursts_write_each_key_once() {
        let mut plan = Plan::new(Scale::Quick, vec![], 1_000, 4);
        plan.min_pass_secs = 0.0;
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        let size = 5_000u64;
        let mut e = Recording::loaded(size, &KeyMap::numbered(), None);
        let mut counting = Counting::new(None, Path::new("."), None).unwrap();
        // The arm beside FASTER scans behind the last burst alone.
        let every = vec![(0, 0), (50, 50), (500, 500), (5_000, 5_000)];
        for (arm, at, scanned) in [
            ("supdb", every.clone(), &LAG_PCT[..]),
            ("supdb-nosync", every, &LAG_PCT[..]),
            ("supdb-heldpartinplace", vec![(5_000, 5_000)], &[100][..]),
        ] {
            e.events.clear();
            let (mut scans, mut bursts) = (Vec::new(), Vec::new());
            lag_sweep(
                &mut e,
                arm,
                Path::new("."),
                size,
                10,
                size - plan.scan_len as u64,
                &plan,
                &payload,
                &mut counting,
                &mut scans,
                &mut bursts,
                false,
                &mut Wrote::new(size, &payload),
            )
            .unwrap();
            // The keys written by the time of each point's scans, and how
            // many.
            let mut written = std::collections::BTreeSet::new();
            let (mut updates, mut points) = (0, Vec::new());
            for ev in &e.events {
                match ev {
                    Ev::Batch(keys) => {
                        updates += keys.len();
                        written.extend(keys.iter().copied());
                    }
                    _ => points.push((written.len(), updates)),
                }
            }
            points.dedup();
            assert_eq!(points, at, "{arm}");
            assert!(written.iter().all(|&k| k < size));
            let named: Vec<u64> = scans.iter().map(|(p, _)| *p).collect();
            assert_eq!(named, scanned, "{arm}");
            let named: Vec<u64> = bursts.iter().map(|(p, _)| *p).collect();
            assert_eq!(
                named,
                LAG_PCT[1..],
                "{arm}: the drained point writes nothing"
            );
        }
    }

    /// Every pass that writes over a loaded store, over an engine that
    /// answers a key it was given anew with its value of before: the bytes
    /// are as many and no pass sees it, and the values are held to what the
    /// pass wrote, which an engine that keeps every write passes. The mixes
    /// are held past their count too.
    #[test]
    fn a_store_that_answers_a_value_of_before_is_refused() {
        use crate::wrote::tests::Keeps;
        let size = 5_000u64;
        let mut plan = Plan::new(Scale::Quick, vec![], size, 4);
        plan.min_pass_secs = 0.0;
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        for shape in [KeyShape::Numbered, KeyShape::Ids, KeyShape::Long] {
            plan.keys = shape;
            let km = plan.keymap(size);
            let held = |what: &str, pass: &mut dyn FnMut(&mut Keeps, &mut Wrote)| {
                for stale in [None, Some(3)] {
                    let mut e = Keeps::new(None);
                    load(&mut e, size, &plan, &payload, Batch::flush, |i| i).unwrap();
                    e.stale = stale;
                    let mut wrote = Wrote::new(size, &payload);
                    pass(&mut e, &mut wrote);
                    let got = wrote.hold(&mut e, "keeps", size, what, |k| key_of(&km, k));
                    match stale {
                        None => assert!(got.unwrap() > 100, "{what}"),
                        Some(_) => {
                            let why = got.unwrap_err();
                            assert!(why.contains(what), "{why}");
                            assert!(why.contains("does not hold the value last"), "{why}");
                        }
                    }
                }
            };
            let mut counting = Counting::new(None, Path::new("."), None).unwrap();
            for (family, salt) in [(&MIX100, 0), (&MIX100S, MIX100S_SEED_SALT)] {
                // Its count alone, and on past it for the minimum.
                for min in [0.0, 0.01] {
                    held("a family", &mut |e, wrote| {
                        let mut inserted = 0;
                        mix_family(
                            e,
                            "keeps",
                            "mix",
                            family,
                            salt,
                            size,
                            &km,
                            3_033,
                            min,
                            &mut inserted,
                            &payload,
                            &mut counting,
                            wrote,
                        )
                        .unwrap();
                        assert!(inserted > 0);
                    });
                }
            }
            held("the sweep", &mut |e, wrote| {
                let (mut scans, mut bursts) = (Vec::new(), Vec::new());
                lag_sweep(
                    e,
                    "keeps",
                    Path::new("."),
                    size,
                    10,
                    size - plan.scan_len as u64,
                    &plan,
                    &payload,
                    &mut counting,
                    &mut scans,
                    &mut bursts,
                    false,
                    wrote,
                )
                .unwrap();
            });
            for &(name, mix, dist) in &THREADED {
                held(name, &mut |e, wrote| {
                    for threads in [1, 3] {
                        let got = threaded_mix(
                            e, name, threads, 6_007, size, &km, 0xAB, mix, dist, &payload, 0.0,
                        )
                        .unwrap();
                        assert_eq!(got.each.len(), threads);
                        assert_eq!(got.each.iter().sum::<u64>(), got.ops);
                        let each = got.each;
                        wrote.owe(move |wrote| threads_writes(size, 0xAB, mix, dist, each, wrote));
                    }
                });
            }
        }
        // The updates beside a reader, on past every key once.
        let mut e = Keeps::new(None);
        let km = KeyMap::numbered();
        load(&mut e, size, &plan, &payload, Batch::flush, |i| i).unwrap();
        for (stale, made) in [(false, size + 700), (true, size + 700)] {
            let (order, mut vrng) = (
                Permutation::new(size, BESIDE_WRITE_SEED),
                Rng::new(BESIDE_VALUE_SEED),
            );
            for i in 0..made - u64::from(stale) {
                let v = payload.get(&mut vrng);
                e.write_batch(&[(&key_of(&km, order.at(i % size)), v)])
                    .unwrap();
            }
            let mut wrote = Wrote::new(size, &payload);
            wrote.owe(move |wrote| beside_writes(size, made, wrote));
            let got = wrote.hold(&mut e, "keeps", size, "beside", |k| key_of(&km, k));
            assert_eq!(got.is_err(), stale, "{got:?}");
            e = Keeps::new(None);
            load(&mut e, size, &plan, &payload, Batch::flush, |i| i).unwrap();
        }
    }

    /// A mix the run's limit cut short is held to the writes it made and no
    /// more: a store that kept each of them passes, and draws made again for
    /// an operation more or fewer refuse it. So of the mixes one after
    /// another, each over the inserts the cut ones before it left, and of
    /// several threads' at once, each cut at its own operation.
    #[test]
    fn a_mix_cut_short_is_held_to_the_writes_it_made() {
        use crate::wrote::tests::Keeps;
        struct Uncut;
        impl Drop for Uncut {
            fn drop(&mut self) {
                crate::cut::AFTER.set(None);
            }
        }
        let _uncut = Uncut;
        // Few enough keys that each is read, and most written before.
        let (size, ops, cut) = (200u64, 3_000u64, 700u64);
        let plan = Plan::new(Scale::Quick, vec![], size, 4);
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        let km = plan.keymap(size);
        let loaded = || {
            let mut e = Keeps::new(None);
            load(&mut e, size, &plan, &payload, Batch::flush, |i| i).unwrap();
            e
        };
        let hold =
            |wrote: &mut Wrote, e: &mut Keeps| wrote.hold(e, "keeps", size, "", |k| key_of(&km, k));
        let mut counting = Counting::new(None, Path::new("."), None).unwrap();
        for (family, salt) in [(&MIX100, 0), (&MIX100S, MIX100S_SEED_SALT)] {
            for w in family {
                // The operations up to and with the last write of the cut
                // mix, and with the first past it.
                let upto = |made: u64| {
                    let mut writes = Vec::new();
                    let draws = Wrote::new(size, &payload).draws();
                    mix_writes(w, salt, size, ops, made, 0, draws, |w| writes.push(w));
                    writes
                };
                let kept = upto(cut);
                if kept.is_empty() {
                    continue;
                }
                let fewer = (0..cut).rev().find(|&n| upto(n).len() < kept.len());
                let more = (cut..ops).find(|&n| upto(n).len() > kept.len());
                let (fewer, more) = (fewer.unwrap(), more.unwrap());
                crate::cut::AFTER.set(Some(cut));
                let mut e = loaded();
                let mut inserted = 0;
                let (made, _) = one_mix(
                    &mut e,
                    "keeps",
                    "mix",
                    w,
                    salt,
                    size,
                    &km,
                    ops,
                    0.0,
                    &mut inserted,
                    &payload,
                )
                .unwrap();
                crate::cut::AFTER.set(None);
                assert_eq!(made, cut, "{}", w.0);
                for (of, stands) in [(made, true), (more, false), (fewer, false)] {
                    let mut wrote = Wrote::new(size, &payload);
                    // The load's values, which a write not drawn leaves.
                    wrote.owe({
                        let w = *w;
                        move |wrote| {
                            let draws = wrote.draws();
                            let mut vrng = Rng::new(0xE1);
                            for i in 0..size {
                                wrote.put((i, draws.next(&mut vrng)));
                            }
                            mix_writes(&w, salt, size, ops, of, 0, draws, |w| wrote.put(w));
                        }
                    });
                    let got = hold(&mut wrote, &mut e);
                    // A key inserted by the write left out is not asked for.
                    let unseen = of == fewer && w.3 > 0;
                    assert_eq!(got.is_ok(), stands || unseen, "{} {of}: {got:?}", w.0);
                }
            }
            // Past a count that inserted nothing an insert rewrites a key
            // drawn, from the space the count's inserts would have widened.
            let few = 30;
            let w = *family.iter().find(|w| w.0 == 'E').unwrap();
            let (mut e, mut inserted) = (loaded(), 0);
            let (made, _) = one_mix(
                &mut e,
                "keeps",
                "mix",
                &w,
                salt,
                size,
                &km,
                few,
                0.01,
                &mut inserted,
                &payload,
            )
            .unwrap();
            assert!(inserted == 0 && made > 1_000, "{inserted} of {made}");
            let mut wrote = Wrote::new(size, &payload);
            wrote.owe(move |wrote| {
                let draws = wrote.draws();
                mix_writes(&w, salt, size, few, made, 0, draws, |w| wrote.put(w));
            });
            assert!(hold(&mut wrote, &mut e).unwrap() > 20);
            crate::cut::AFTER.set(Some(cut));
            let (mut e, mut wrote, mut inserted) = (loaded(), Wrote::new(size, &payload), 0);
            mix_family(
                &mut e,
                "keeps",
                "mix",
                family,
                salt,
                size,
                &km,
                ops,
                0.0,
                &mut inserted,
                &payload,
                &mut counting,
                &mut wrote,
            )
            .unwrap();
            crate::cut::AFTER.set(None);
            assert!(hold(&mut wrote, &mut e).unwrap() > 100);
        }
        for &(name, mix, dist) in &THREADED {
            crate::cut::AFTER.set(Some(cut));
            let mut e = loaded();
            let got = threaded_mix(
                &mut e, name, 3, ops, size, &km, 0xAB, mix, dist, &payload, 0.0,
            )
            .unwrap();
            crate::cut::AFTER.set(None);
            assert_eq!(got.each, [cut; 3], "{name}");
            let mut wrote = Wrote::new(size, &payload);
            let each = got.each;
            wrote.owe(move |wrote| threads_writes(size, 0xAB, mix, dist, each, wrote));
            assert!(hold(&mut wrote, &mut e).unwrap() > 50);
        }
    }

    /// A pass over a real store holds its writes before each read-through
    /// that follows some, and after the last count taken of each store.
    #[test]
    fn a_pass_holds_what_it_wrote_on_every_store_it_writes_over() {
        let root = std::env::temp_dir().join(format!("supdb-bench-wrote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(Scale::Quick, vec!["supdb".into()], 2_000, 4);
        plan.min_pass_secs = 0.0;
        plan.passes =
            Passes::parse("mixes,mixes-scrambled,lag,beside,beside-paced,mixes-threaded,ycsb")
                .unwrap();
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        crate::wrote::HELD.take();
        one_pass("supdb", &root, 2_000, 1, &plan, &payload, None).unwrap();
        let held = crate::wrote::HELD.take();
        let after: Vec<(&str, usize)> = held.iter().map(|(a, n, _)| (a.as_str(), *n)).collect();
        assert_eq!(
            after,
            [
                ("mix100", 6),
                ("the mixes", 6),
                ("a burst", 1),
                ("a burst", 1),
                ("a burst", 1),
                ("the bursts", 2 + BESIDE_RATES.len()),
                (
                    "the threads' mixes",
                    THREADED.len() * (1 + plan.threads.len())
                ),
                ("ycsb1", 5),
                ("ycsb1", 1)
            ]
        );
        // The bursts before each have written no key, a hundredth of them
        // and a tenth.
        let of: Vec<usize> = held.iter().map(|(_, _, n)| *n).collect();
        assert_eq!(of[2..5], [0, 20, 200]);
        assert!(
            of.iter().skip(5).chain(&of[..2]).all(|n| *n > 50),
            "{held:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The chase floor's ring is one cycle: a walk from any line meets every
    /// line of the buffer before it is back.
    #[test]
    fn the_chase_floors_ring_is_one_cycle_through_every_line() {
        for lines in [1usize, 2, 1_000, MEM_FLOOR_BYTES / 64] {
            let ring = chase_ring(lines);
            let (mut at, mut steps) = (0usize, 0usize);
            loop {
                at = ring[at] as usize;
                steps += 1;
                if at == 0 {
                    break;
                }
            }
            assert_eq!(steps, lines);
        }
    }

    /// What the log floors ask of their file.
    #[derive(Default)]
    struct LogAsks {
        asks: Vec<&'static str>,
        batches: Vec<Vec<u8>>,
    }

    impl Log for LogAsks {
        fn append(&mut self, batch: &[u8]) -> std::io::Result<()> {
            self.asks.push("append");
            self.batches.push(batch.to_vec());
            Ok(())
        }
        fn barrier(&mut self) -> std::io::Result<()> {
            self.asks.push("barrier");
            Ok(())
        }
        fn rewind(&mut self) -> std::io::Result<()> {
            self.asks.push("rewind");
            Ok(())
        }
    }

    /// The rung's log floor writes the rung's own records, of any shape of
    /// key, a barrier a batch, into a file its first writing made as long:
    /// no barrier carries the file's growth.
    #[test]
    fn the_rungs_log_floor_writes_its_records_over_a_file_as_long() {
        let payload = Payload::new(100, 0.5, 0xE1);
        let n = WAL_FLOOR_BATCHES as usize;
        for shape in [KeyShape::Numbered, KeyShape::Ids, KeyShape::Long] {
            let mut plan = Plan::new(Scale::Quick, vec![], 1_000, 4);
            plan.keys = shape;
            let km = plan.keymap(200_000);
            let mut log = LogAsks::default();
            let twice = |log: &mut LogAsks| -> Result<f64, String> {
                by_width!(km.width(), written_twice::<N>(log, &plan, &km, &payload))
            };
            assert!(twice(&mut log).unwrap() > 0.0);
            assert_eq!(log.asks[..n], vec!["append"; n]);
            assert_eq!(log.asks[n], "rewind");
            assert_eq!(log.asks[n + 1..], ["append", "barrier"].repeat(n));
            let bytes = |b: &[Vec<u8>]| b.iter().map(Vec::len).sum::<usize>();
            assert_eq!(bytes(&log.batches[..n]), bytes(&log.batches[n..]));
            // The second record of the timed pass, after the first's frame.
            let width = shape.key_len();
            let record = &log.batches[n][width + 100 + 8..];
            assert_eq!(record[..4], (width as u32).to_le_bytes());
            fn key<const N: usize>(km: &KeyMap) -> Result<Vec<u8>, String> {
                let mut kb = [0u8; N];
                km.key_into(1, &mut kb);
                Ok(kb.to_vec())
            }
            let key = || -> Result<Vec<u8>, String> { by_width!(width, key::<N>(&km)) };
            let key = key().unwrap();
            assert_eq!(record[4..4 + width], key[..], "{shape:?}");
        }
    }

    /// The shuffled load asks, after it, whether a forced arm's form covers
    /// the pass's second store -- the call site of a refusal that a real arm
    /// reaches red only when its merges outlast the settle's rounds.
    #[test]
    fn the_shuffled_load_asks_whether_a_forced_arm_covers_the_second_store() {
        let plan = Plan::new(Scale::Quick, vec![], 1_000, 4);
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        let phase = |z: Option<ZState>| {
            let mut e = Telling {
                z,
                gets: 0,
                short: 0,
            };
            let counting = Counting::new(None, Path::new("."), None).unwrap();
            shuffled_load(
                &mut e,
                "supdb-nocachezpages",
                1_000,
                &plan,
                &payload,
                &counting,
            )
        };
        let covered = ZState {
            forced: true,
            partitions: 12,
            form_files: 12,
            files: 12,
            ..ZState::default()
        };
        assert!(phase(Some(covered)).unwrap().secs >= 0.0);
        assert!(
            phase(None).is_ok(),
            "an engine with no form is asked nothing"
        );
        let part = phase(Some(ZState {
            form_files: 9,
            files: 9,
            ..covered
        }))
        .unwrap_err();
        assert!(
            part.contains("9 of 12") && part.contains("after the shuffled load"),
            "{part}"
        );
        let stray = phase(Some(ZState {
            stray: 1,
            ..covered
        }))
        .unwrap_err();
        assert!(stray.contains("1 other files"), "{stray}");
        let out = phase(Some(ZState {
            damaged: 1,
            ..covered
        }))
        .unwrap_err();
        assert!(out.contains("out of service"), "{out}");
    }

    /// A stride arm is held after the ordered load to a store with a stride
    /// file in it, beside the coverage rules every forced arm is held to:
    /// green with one or more, red with none whatever its coverage, and at
    /// no other stage, since the shuffled store's merge outputs are the
    /// counts' to read; a block arm, which asks for no stride form, is
    /// asked for none.
    #[test]
    fn a_stride_arm_with_no_stride_file_after_the_load_is_refused() {
        let covered = ZState {
            forced: true,
            stride: true,
            partitions: 18,
            form_files: 18,
            files: 18,
            stride_files: 18,
            ..ZState::default()
        };
        let run = |stage, z: ZState| zpages_refusal("supdb-nocachezstride", 1_000, stage, Some(z));
        assert!(run(ZStage::Loaded, covered).is_ok());
        let some = ZState {
            stride_files: 1,
            ..covered
        };
        assert!(
            run(ZStage::Loaded, some).is_ok(),
            "a partition declined is a block file, and the counts say why"
        );
        let none = ZState {
            stride_files: 0,
            ..covered
        };
        let why = run(ZStage::Loaded, none).unwrap_err();
        assert!(
            why.starts_with("supdb-nocachezstride at 1000: ")
                && why.contains("none of 18 form files is a stride file after the load"),
            "{why}"
        );
        for stage in [ZStage::Read, ZStage::Shuffled] {
            let z = ZState { reads: 10, ..none };
            assert!(run(stage, z).is_ok(), "{stage:?}");
        }
        // The coverage rules come first, and hold a stride arm as they hold
        // the block arm.
        let short = ZState {
            form_files: 17,
            files: 17,
            stride_files: 17,
            ..covered
        };
        assert!(run(ZStage::Loaded, short).unwrap_err().contains("17 of 18"));
        // A block arm is asked for no stride file.
        let block = ZState {
            stride: false,
            stride_files: 0,
            ..covered
        };
        assert!(run(ZStage::Loaded, block).is_ok());
        // Nor is an arm with the compact form off, which carries the
        // engine's stride form as an option nothing of it reaches: no
        // partition has a form file of either kind, at any stage.
        let off = ZState {
            stride: true,
            partitions: 3,
            ..ZState::default()
        };
        for stage in [ZStage::Loaded, ZStage::Read, ZStage::Shuffled] {
            assert!(
                zpages_refusal("supdb-nozpages", 1_000, stage, Some(off)).is_ok(),
                "{stage:?}"
            );
        }
    }

    /// The ordered load asks, after it, whether a stride arm's store holds
    /// a stride file -- the call site of a refusal that a real arm reaches
    /// red only over keys or values the form does not take, so it is asked
    /// of something that can lie, and then of a real stride arm's store of
    /// keys with holes in their run, which declines the form in every
    /// partition and is the state the refusal is for.
    #[test]
    fn the_ordered_load_asks_whether_a_stride_arm_built_the_stride_form() {
        let counting = Counting::new(None, Path::new("."), None).unwrap();
        let plan = Plan::new(Scale::Quick, vec![], 1_000, 4);
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        let covered = ZState {
            forced: true,
            stride: true,
            partitions: 3,
            form_files: 3,
            files: 3,
            stride_files: 3,
            ..ZState::default()
        };
        let phase = |z: Option<ZState>| {
            let mut e = Telling {
                z,
                gets: 0,
                short: 0,
            };
            ordered_load(
                &mut e,
                "supdb-nocachezstride",
                1_000,
                &plan,
                &payload,
                &counting,
            )
        };
        assert!(phase(Some(covered)).is_ok());
        assert!(
            phase(None).is_ok(),
            "an engine with no form is asked nothing"
        );
        let none = phase(Some(ZState {
            stride_files: 0,
            ..covered
        }))
        .unwrap_err();
        assert!(none.contains("is a stride file after the load"), "{none}");
        // The block form's rules are asked at the same site.
        let raw = phase(Some(ZState {
            form_files: 0,
            files: 0,
            stride_files: 0,
            ..covered
        }))
        .unwrap_err();
        assert!(raw.contains("none of 3 partitions"), "{raw}");

        // A real stride arm over every other number: the shape and the one
        // value of one width, and holes in the run.
        let root =
            std::env::temp_dir().join(format!("supdb-bench-zstrideload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let state = |dir: &str, step: u64| {
            let d = root.join(dir);
            std::fs::create_dir_all(&d).unwrap();
            let mut e = engines::open("supdb-nocachezstride", &d, 1).unwrap();
            let value = [7u8; 100];
            let mut keys = Vec::new();
            for i in 0..30_000u64 {
                let mut k = [0u8; KEY_SIZE];
                crate::workload::db_key_into(step * i, &mut k);
                keys.push(k);
            }
            for chunk in keys.chunks(1_000) {
                let items: Vec<(&[u8], &[u8])> =
                    chunk.iter().map(|k| (&k[..], &value[..])).collect();
                e.write_batch(&items).unwrap();
            }
            e.sync().unwrap();
            e.zpages_state()
        };
        let holed = state("holed", 2);
        let why =
            zpages_refusal("supdb-nocachezstride", 30_000, ZStage::Loaded, holed).unwrap_err();
        assert!(
            why.contains("is a stride file after the load"),
            "{holed:?}: {why}"
        );
        let run = state("run", 1);
        assert!(
            zpages_refusal("supdb-nocachezstride", 30_000, ZStage::Loaded, run).is_ok(),
            "{run:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An engine that holds the keys it is told to and nothing else: the
    /// recovery check asked of something that can lie, since a real
    /// engine's reopened store is never one the refusals are for.
    struct Holding {
        /// Keys below this are held, but for `gone`; none at or above it,
        /// but for `stray`.
        below: u64,
        gone: Vec<u64>,
        stray: Vec<u64>,
        /// The value of each key, in the keys' order.
        values: std::rc::Rc<Vec<Vec<u8>>>,
    }

    impl Engine for Holding {
        fn name(&self) -> &'static str {
            "holding"
        }
        fn features(&self) -> engines::Features {
            engines::Features {
                durable_commit: true,
                transactions: false,
                checksums: false,
                reopen_for_write: false,
                read_your_writes: true,
                ordered_scan: true,
                write_calls: true,
            }
        }
        fn write_batch(&mut self, _: &[(&[u8], &[u8])]) -> engines::Res<()> {
            Ok(())
        }
        fn get(&mut self, key: &[u8]) -> engines::Res<usize> {
            let k = key_number(key);
            let held = (k < self.below && !self.gone.contains(&k)) || self.stray.contains(&k);
            Ok(if held {
                engines::consumed(&self.values[k as usize])
            } else {
                0
            })
        }
        fn range(&mut self, _: &[u8], _: usize) -> engines::Res<usize> {
            Ok(0)
        }
        fn sync(&mut self) -> engines::Res<()> {
            Ok(())
        }
        fn size_bytes(&self) -> u64 {
            0
        }
        fn thread_reader(&self) -> engines::Res<engines::ReaderOpener> {
            Err("no reader".into())
        }
    }

    /// What a run says it takes is within a factor of two of what the banked
    /// full rows of the default roster took, a rung at a time; and what it
    /// asks follows its plan: the rungs, the reps and the memory.
    #[test]
    fn the_time_a_run_says_it_takes_is_the_banked_rows() {
        let mut rungs = 0;
        for name in ["20261219T134122Z-4c44eb6", "20261219T180759Z-4c44eb6"] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("runs/full/{name}.json"));
            let row = Row::read(&path).unwrap();
            let arms: std::collections::BTreeSet<_> =
                row.measurements.iter().map(|m| m.arm.clone()).collect();
            let mut at: std::collections::BTreeMap<u64, (f64, usize)> = Default::default();
            for m in &row.measurements {
                let Some(z) = m.size else { continue };
                let (secs, reps) = at.entry(z).or_default();
                *reps = (*reps).max(m.samples.len());
                if m.quantity == "secs" || m.quantity.starts_with("secs_") {
                    *secs += m.samples.iter().sum::<f64>();
                }
            }
            // The floors are an arm of the row's and none of a run's.
            let arms = arms.iter().filter(|a| *a != "floor").count();
            for (z, (secs, reps)) in at {
                let took = secs / (arms * reps) as f64;
                let said = super::round_secs(z);
                assert!(
                    said < 2.0 * took && took < 2.0 * said,
                    "{z}: {took} and {said}"
                );
                rungs += 1;
            }
        }
        assert_eq!(rungs, 6);

        let root = std::env::temp_dir();
        let plan = |top| super::Plan::new(crate::Scale::Full, vec!["supdb".into()], top, 4);
        let small = super::asks(&plan(10_000), &root);
        assert!(
            small.starts_with("up to 10000 keys, 0.0 GB of records; "),
            "{small}"
        );
        assert!(small.contains(" minutes of timed passes"), "{small}");
        assert!(!small.contains("past memory"), "{small}");
        // It is not the run's length, and says so; nor is it that of longer
        // values, which only a run of them is told.
        let whole = "; the run takes longer than its timed passes, by what is done between them";
        assert!(small.ends_with(whole), "{small}");
        assert!(!small.contains("with values of"), "{small}");
        let mut long = plan(10_000);
        long.value_size = 1024;
        let long = super::asks(&long, &root);
        let more = " of timed passes with values of 100 bytes, and more with these of 1024; the";
        assert!(long.contains(more), "{long}");
        let vast = super::asks(&plan(10_000_000_000), &root);
        assert!(vast.contains(" days of timed passes, and more for the stores past memory"));
        let mut twice = plan(3_000_000);
        let hours = |p: &super::Plan| -> f64 {
            let said = super::asks(p, &root);
            let at = said.split("; about ").nth(1).unwrap();
            at.split(' ').next().unwrap().parse().unwrap()
        };
        let once = hours(&twice);
        twice.reps = 2 * twice.reps + 1;
        assert!((hours(&twice) / once - 2.0).abs() < 0.1);
    }

    /// A cold open's drop leaves no page of the store's files in the page
    /// cache, a file in a subdirectory included, and `resident_pages` sees
    /// the pages a read put there: the positive control, without which a
    /// count of zero would say nothing of the drop.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_cold_opens_drop_leaves_no_page_of_the_store_resident() {
        let root = std::env::temp_dir().join(format!("supdb-next-colddrop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let files = [root.join("a"), root.join("sub").join("b")];
        for f in &files {
            std::fs::write(f, vec![7u8; 1 << 20]).unwrap();
            let _ = std::fs::read(f).unwrap();
        }
        let resident = |f: &Path| resident_pages(&std::fs::File::open(f).unwrap());
        assert!(
            files.iter().all(|f| resident(f) > 0),
            "a file just written and read is in the page cache, or the count is blind"
        );
        drop_from_cache(&root).unwrap();
        for f in &files {
            assert_eq!(resident(f), 0, "{} kept pages past the drop", f.display());
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The room a rung is asked for follows what its passes stand on the
    /// disk at once: a rewrite under a held snapshot keeps the old store
    /// beside the new one, and a small store's logs are not in proportion.
    #[test]
    fn a_rungs_disk_need_follows_its_passes() {
        let mut plan = Plan::new(Scale::Full, vec![], 1_000_000, 4);
        assert!(plan.passes.lag && plan.bound.is_none());
        let held = if cfg!(target_os = "linux") { 7 } else { 3 };
        assert_eq!(
            disk_need(&plan, 1_000_000),
            116_000_000 * held + (128 << 20)
        );
        plan.keys = KeyShape::Long;
        assert_eq!(
            disk_need(&plan, 1_000_000),
            164_000_000 * held + (128 << 20)
        );
        plan.keys = KeyShape::Numbered;
        let mut without = plan.clone();
        without.passes.lag = false;
        assert_eq!(disk_need(&without, 10_000), 1_160_000 * 3 + (128 << 20));
        plan.bound = Some(
            serde_json::from_str(
                r#"{"group":"/nonexistent","parent":"/nonexistent","limit":1073741824}"#,
            )
            .unwrap(),
        );
        assert_eq!(disk_need(&plan, 10_000), 1_160_000 * 3 + (128 << 20));
    }

    /// A cold open's copy is the store it is of, holes included: a file as
    /// long as LMDB's map holds the same bytes at the same length in the
    /// copy and takes no more of the device, whether it ends in a hole or
    /// in data, and a file of nothing stays one.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_cold_opens_copy_keeps_the_holes_of_the_store() {
        use std::os::unix::fs::MetadataExt as _;
        let root = std::env::temp_dir().join(format!("supdb-next-coldcopy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let len = 64u64 << 20;
        let write = |name: &str, at: &[u64]| {
            let f = std::fs::File::create(root.join(name)).unwrap();
            f.set_len(len).unwrap();
            for &at in at {
                f.write_all_at(&[7u8; 5_000], at).unwrap();
            }
            f.sync_all().unwrap();
        };
        write("ends-in-a-hole", &[0, 20_000_000]);
        write("ends-in-data", &[1 << 20, len - 5_000]);
        write("sub/all-hole", &[]);
        std::fs::write(root.join("empty"), b"").unwrap();
        let copy = cold_copy(&root).unwrap();
        for name in ["ends-in-a-hole", "ends-in-data", "sub/all-hole", "empty"] {
            let (from, to) = (root.join(name), copy.join(name));
            assert!(
                std::fs::read(&from).unwrap() == std::fs::read(&to).unwrap(),
                "{name}: the copy holds other bytes"
            );
            std::fs::File::open(&to).unwrap().sync_all().unwrap();
            let took = |f: &Path| std::fs::metadata(f).unwrap().blocks() * 512;
            assert!(
                took(&to) <= took(&from),
                "{name}: the copy takes {} bytes of the device and the file {}",
                took(&to),
                took(&from)
            );
        }
        std::fs::remove_dir_all(&copy).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The recovery check counts the tail of batches a store does not hold
    /// and refuses every store nobody was promised: a durable store short
    /// of a batch, a batch in part, a batch behind a missing one, a key of
    /// the staged tail, and a timed read that disagrees with the walk.
    #[test]
    fn a_reopened_store_is_held_to_what_was_acknowledged() {
        let plan = Plan::new(Scale::Quick, vec![], 10_000, 4);
        let (size, batch, value) = (10_000u64, plan.batch as u64, plan.value_size);
        assert_eq!(
            batch, 1_000,
            "the fixtures below are in batches of a thousand"
        );
        let payload = Payload::new(value, plan.compress, 0xE1);
        let mut vrng = Rng::new(0xE1);
        let values: std::rc::Rc<Vec<Vec<u8>>> = std::rc::Rc::new(
            (0..size + 2 * batch)
                .map(|_| payload.get(&mut vrng).to_vec())
                .collect(),
        );
        let store = |below: u64, gone: &[u64], stray: &[u64]| Holding {
            below,
            gone: gone.to_vec(),
            stray: stray.to_vec(),
            values: values.clone(),
        };
        let ask = |mut e: Holding, durable: bool, got: usize| {
            unrecovered(&mut e, "holding", size, &plan, None, durable, got)
        };
        // Every batch held: nothing lost under either guarantee.
        assert_eq!(ask(store(size, &[], &[]), true, value), Ok(0));
        assert_eq!(ask(store(size, &[], &[]), false, value), Ok(0));
        // The last two batches gone: a buffered store's count, a durable
        // store's refusal.
        assert_eq!(ask(store(8_000, &[], &[]), false, 0), Ok(2));
        let why = ask(store(8_000, &[], &[]), true, 0).unwrap_err();
        assert!(
            why.contains("lost 2 of the 10 batches") && why.contains("from batch 8"),
            "{why}"
        );
        // Every batch gone is still a prefix, of none.
        assert_eq!(ask(store(0, &[], &[]), false, 0), Ok(10));
        // A batch in part, by either end and by a key between them.
        for gone in [3_000, 3_501, 3_999] {
            let why = ask(store(size, &[gone], &[]), false, value).unwrap_err();
            assert!(
                why.contains("holds batch 3 in part: 999 of the 1000 keys"),
                "{why}"
            );
        }
        // One key of a batch the store does not hold.
        let why = ask(store(8_000, &[], &[9_001]), false, 0).unwrap_err();
        assert!(
            why.contains("holds batch 9 in part: 1 of the 1000"),
            "{why}"
        );
        // A value of the right length that is another key's, and one short.
        for (at, other) in [(3_501, values[0].clone()), (3_501, vec![7; value - 1])] {
            let mut lies = (*values).clone();
            let n = other.len();
            lies[at] = other;
            let mut e = store(size, &[], &[]);
            e.values = std::rc::Rc::new(lies);
            let why = ask(e, false, value).unwrap_err();
            assert!(
                why.contains(&format!(
                    "holds {n} bytes for the key loaded at 3501, in batch 3"
                )),
                "{why}"
            );
        }
        // Under a bound a batch is read by its two ends and nothing between.
        let mut bounded = Plan::new(Scale::Quick, vec![], 10_000, 4);
        bounded.bound = Some(
            serde_json::from_str(
                r#"{"group":"/nonexistent","parent":"/nonexistent","limit":1073741824}"#,
            )
            .unwrap(),
        );
        let two = |gone: u64| {
            let mut e = store(size, &[gone], &[]);
            unrecovered(&mut e, "holding", size, &bounded, None, false, value)
        };
        assert_eq!(two(3_501), Ok(0));
        for gone in [3_000, 3_999] {
            let why = two(gone).unwrap_err();
            assert!(why.contains("in part: 1 of the 2 keys"), "{why}");
        }
        // A batch held behind one that is not.
        let why = ask(
            store(5_000, &[], &(7_000..8_000).collect::<Vec<_>>()),
            false,
            0,
        )
        .unwrap_err();
        assert!(why.contains("holds batch 7 and not batch 5"), "{why}");
        // A key of the staged tail, anywhere in it.
        for stray in [size, size + batch - 1] {
            let why = ask(store(size, &[], &[stray]), true, value).unwrap_err();
            assert!(why.contains(&format!("key {stray} of the tail")), "{why}");
        }
        // The first key past the tail is nobody's, and is not asked for.
        assert_eq!(ask(store(size, &[], &[size + batch]), true, value), Ok(0));
        // The timed read agrees with the walk: a hit over a store short of
        // its last batch, a miss over a whole one, and a value of another
        // length are each refused.
        for (below, got) in [(8_000, value), (size, 0), (size, value - 1), (8_000, 7)] {
            let why = ask(store(below, &[], &[]), false, got).unwrap_err();
            assert!(
                why.contains("for the last key committed"),
                "{below} {got}: {why}"
            );
        }
        // A last batch shorter than the others is whole at its own length.
        let short = |below: u64, durable: bool, got: usize| {
            let mut e = store(below, &[], &[]);
            unrecovered(&mut e, "holding", 9_500, &plan, None, durable, got)
        };
        assert_eq!(short(9_500, true, value), Ok(0));
        assert_eq!(short(9_000, false, 0), Ok(1));
        let why = short(9_400, false, 0).unwrap_err();
        assert!(why.contains("holds batch 9 in part"), "{why}");
    }

    /// An engine for the reads beside a rewrite: each batch it is handed
    /// waits a little, as a commit does, and its thread reader hands back
    /// `got` bytes for any key, failing at its open where `open_fails`,
    /// and counts the times it is asked for the last commit.
    struct Rewriting {
        batches: u64,
        keys: Vec<u64>,
        got: usize,
        open_fails: bool,
        /// How long every batch waits, where not zero.
        slow_ms: u64,
        /// What was asked of it, a run of batches one entry.
        calls: Vec<&'static str>,
        /// When each batch came.
        at: Vec<Instant>,
        freshened: std::sync::Arc<std::sync::atomic::AtomicU64>,
        /// The batch that waits until the reader has asked, where one does.
        awaits: Option<u64>,
    }

    /// What a read and a batch of a `Rewriting` read of the device, far
    /// apart and far past anything a test's threads read.
    const READER_BYTES: u64 = 1 << 30;
    const WRITER_BYTES: u64 = 1 << 50;

    struct RewritingReader {
        got: usize,
        freshened: std::sync::Arc<std::sync::atomic::AtomicU64>,
    }

    impl engines::ThreadReader for RewritingReader {
        fn get(&mut self, _: &[u8]) -> engines::Res<usize> {
            let (bytes, faults) = OWN_COUNTS.with(|c| c.get());
            OWN_COUNTS.with(|c| c.set((bytes + READER_BYTES, faults + 1_000)));
            Ok(self.got)
        }
        fn range(&mut self, _: &[u8], _: usize) -> engines::Res<usize> {
            Ok(0)
        }
        fn fresh(&mut self) -> engines::Res<()> {
            self.freshened
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }
    }

    impl Engine for Rewriting {
        fn name(&self) -> &'static str {
            "rewriting"
        }
        fn features(&self) -> engines::Features {
            engines::Features {
                durable_commit: true,
                transactions: false,
                checksums: false,
                reopen_for_write: false,
                read_your_writes: true,
                ordered_scan: true,
                write_calls: true,
            }
        }
        fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> engines::Res<()> {
            self.batches += 1;
            self.at.push(Instant::now());
            if self.calls.last() != Some(&"write") {
                self.calls.push("write");
            }
            self.keys.extend(items.iter().map(|(k, _)| key_number(k)));
            let (bytes, faults) = OWN_COUNTS.with(|c| c.get());
            OWN_COUNTS.with(|c| c.set((bytes + WRITER_BYTES, faults)));
            // Every commit 2 ms, and the second 12: a tail and a median
            // that differ, so a p99 taken as the median is told.
            let ms = match (self.slow_ms, self.batches) {
                (0, 2) => 12,
                (0, _) => 2,
                (slow, _) => slow,
            };
            // The batch a test names waits for the reader to have taken a
            // commit, however late its thread runs, and a minute at most.
            let t = Instant::now();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(ms));
                let taken = self.freshened.load(std::sync::atomic::Ordering::Relaxed) > 0;
                if taken || self.awaits != Some(self.batches) || t.elapsed().as_secs() >= 60 {
                    return Ok(());
                }
            }
        }
        fn get(&mut self, _: &[u8]) -> engines::Res<usize> {
            if self.calls.last() != Some(&"read") {
                self.calls.push("read");
            }
            Ok(self.got)
        }
        fn range(&mut self, _: &[u8], _: usize) -> engines::Res<usize> {
            Ok(0)
        }
        fn sync(&mut self) -> engines::Res<()> {
            self.calls.push("sync");
            Ok(())
        }
        fn settle(&mut self) -> engines::Res<()> {
            self.calls.push("settle");
            Ok(())
        }
        fn size_bytes(&self) -> u64 {
            0
        }
        fn thread_reader(&self) -> engines::Res<engines::ReaderOpener> {
            let (got, fails, freshened) = (self.got, self.open_fails, self.freshened.clone());
            Ok(Box::new(move || {
                if fails {
                    return Err("the reader would not open".into());
                }
                Ok(Box::new(RewritingReader { got, freshened }) as Box<dyn engines::ThreadReader>)
            }))
        }
    }

    fn rewriting(got: usize, open_fails: bool) -> Rewriting {
        Rewriting {
            batches: 0,
            keys: Vec::new(),
            got,
            open_fails,
            slow_ms: 0,
            calls: Vec::new(),
            at: Vec::new(),
            freshened: Default::default(),
            awaits: None,
        }
    }

    /// The reads beside a rewrite run from the reader's readiness to the
    /// last commit: every commit is timed, the reader read throughout,
    /// and it took the last commit before the read after each one, never
    /// more often than there were commits.
    #[test]
    fn reads_beside_a_rewrite_are_timed_and_see_each_commit() {
        // The rewrite's count alone, no minimum stretching it.
        let mut plan = Plan::new(Scale::Quick, vec![], 5_500, 4);
        plan.min_pass_secs = 0.0;
        let payload = Payload::new(100, 0.5, 0xE1);
        let mut e = rewriting(100, false);
        e.awaits = Some(6);
        let mut counting = Counting::new(None, Path::new("."), None).unwrap();
        let b = beside_rewrite(&mut e, "rewriting", 5_500, &plan, &payload, &mut counting).unwrap();
        assert_eq!(
            e.batches, 6,
            "a store's worth in batches of a thousand, the last short"
        );
        assert_eq!(b.commits, 6);
        assert!(b.reads > 0 && b.reads_s > 0.0);
        let fresh = e.freshened.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            (1..=6).contains(&fresh),
            "freshened {fresh} times over 6 commits"
        );
        assert!(b.read_p50_us <= b.read_p99_us && b.read_p99_us <= b.read_p999_us);
        assert!(
            b.commit_p99_us >= 12_000.0,
            "the slowest commit waits 12 ms: {}",
            b.commit_p99_us
        );
        assert!(b.commit_p99_us <= b.commit_p999_us);
        assert!(b.updates_s > 0.0);
        // The updates are of every key, once.
        e.keys.sort_unstable();
        assert_eq!(e.keys, (0..5_500).collect::<Vec<_>>());
        // An operation is a read or an update, and both threads' own reads
        // of the device are the operating threads'.
        let (workload, suffix, ops) = &counting.ops[0];
        assert_eq!((workload.as_str(), suffix.as_str()), (BESIDE_WORKLOAD, ""));
        assert_eq!(*ops, b.reads + 5_500);
        #[cfg(target_os = "linux")]
        {
            let (bytes, faults) = b.own.expect("counters");
            assert_eq!(bytes / WRITER_BYTES, 6, "the writer's: {bytes}");
            assert_eq!(bytes % WRITER_BYTES / READER_BYTES, b.reads);
            assert_eq!(faults / 1_000, b.reads);
        }
    }

    /// A rewrite is priced to the end of a sync, where a buffered commit's
    /// bytes reach the device, and of what the sync leaves in flight.
    #[test]
    fn a_rewrite_is_priced_to_the_end_of_its_sync() {
        let mut plan = Plan::new(Scale::Quick, vec![], 1_500, 4);
        plan.min_pass_secs = 0.0;
        let payload = Payload::new(100, 0.5, 0xE1);
        let mut e = rewriting(100, false);
        let mut c = Counting::new(None, Path::new("."), None).unwrap();
        beside_rewrite_priced(&mut e, "rewriting", 1_500, &plan, &payload, &mut c).unwrap();
        // What the pass before left in memory is written before the window.
        assert_eq!(e.calls, ["sync", "settle", "write", "sync", "settle"]);
    }

    /// The `threads` store is opened with FASTER's log whole, and no other
    /// store of a pass is.
    #[test]
    fn the_threads_store_alone_is_opened_with_its_log_whole() {
        let root = std::env::temp_dir().join(format!("supdb-next-logwhole-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(Scale::Quick, vec![], 10_000, 4);
        plan.min_pass_secs = 0.0;
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        for (passes, whole) in [("load", false), ("mixes-threaded", true)] {
            plan.passes = Passes::parse(passes).unwrap();
            engines::OPENED_AT.with(|o| o.borrow_mut().clear());
            one_pass("supdb", &root.join("s"), 10_000, 1, &plan, &payload, None).unwrap();
            let opened = engines::OPENED_AT.with(|o| o.take());
            let last = opened.last().expect("a store opened");
            assert_eq!(last.log_whole, whole, "{passes}: {opened:?}");
            assert_eq!(
                opened.iter().filter(|s| s.log_whole).count(),
                usize::from(whole)
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Updates offered at a rate are made at it, whatever the engine could
    /// take, and a commit is timed from when it was due: one slow commit is
    /// in the time of those it held up.
    #[test]
    fn updates_offered_at_a_rate_are_made_at_it_and_timed_from_when_they_were_due() {
        let plan = Plan::new(Scale::Quick, vec![], 1_500, 4);
        let payload = Payload::new(100, 0.5, 0xE1);
        let mut c = Counting::new(None, Path::new("."), None).unwrap();
        for offered in BESIDE_RATES {
            let mut e = rewriting(100, false);
            let before = Instant::now();
            let mut warmed = 0;
            let p = beside_paced(
                &mut e,
                "rewriting",
                1_500,
                &plan,
                &payload,
                &mut c,
                offered,
                &mut warmed,
            )
            .unwrap();
            assert_eq!(warmed, 1);
            let rate = offered.rate;
            let made = p.got.updates_s / rate as f64;
            assert!(made <= 1.0, "{rate} a second: {p:?}");
            assert!(p.got.secs >= offered.secs && p.got.reads > 0, "{p:?}");
            assert_eq!(p.got.commits as f64, rate as f64 * offered.secs / 1e3);
            // Each came when it was due and not before.
            let apart = std::time::Duration::from_secs_f64(1_000.0 / rate as f64);
            for (b, at) in e.at.iter().enumerate() {
                assert!(at.duration_since(before) >= apart * b as u32);
            }
            assert_eq!(p.workload(), offered.workload);
            // By no margin of the machine's: an arm at 95% of the rate held it.
            for (took, held) in [(0.95, true), (0.949, false)] {
                let mut p = p;
                p.got.updates_s = took * rate as f64;
                assert_eq!(p.left_out().is_none(), held, "{took}");
                assert_eq!(p.cells().len() > 1, held, "{took}");
            }
            assert_eq!(c.ops.last().unwrap().0, offered.workload);
            assert!(c.cpu.iter().all(|(w, ..)| w != offered.workload));
        }
        // Every commit of 20 ms where one is due each 10: the last is due
        // at 0.99 s and done at 2, so late by the queue and not by its own
        // length, and the arm did not hold the rate.
        let mut e = rewriting(100, false);
        e.slow_ms = 20;
        let p = beside_paced(
            &mut e,
            "rewriting",
            1_500,
            &plan,
            &payload,
            &mut c,
            BESIDE_RATES[2],
            &mut 0,
        )
        .unwrap();
        assert!(p.got.commit_p99_us > 500_000.0, "{p:?}");
        let (cell, why) = p.left_out().expect("not held");
        // The row says so of a rep it holds, and no rate held is in it.
        let mut held = p;
        held.got.updates_s = 100_000.0;
        let named = [("rewriting".into(), format!("{cell} at 1500, rep 2: {why}"))];
        assert_eq!(without(&None, &[held, p], "rewriting", 1_500, 2), named);
        assert_eq!(without(&None, &[p], "rewriting", 1_500, 0), []);
        assert_eq!(e.calls, ["settle", "read", "write"], "none owed, and warm");
        assert_eq!(cell, "beside-100k reads, tails and bytes read");
        assert!(why.contains("of the 100000 offered"), "{why}");
        let cells: Vec<_> = p.cells().iter().map(|(q, _)| *q).collect();
        assert_eq!(cells, ["updates_per_s"]);
    }

    /// The rewrite's updates are priced at the device: every one is in the
    /// log at the least, so a durable store writes a byte or more for each
    /// of theirs, and none is counted where no device is under the store.
    #[test]
    fn a_rewrites_updates_are_priced_in_the_bytes_the_device_wrote() {
        let root =
            std::env::temp_dir().join(format!("supdb-next-besidebpb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(Scale::Quick, vec![], 20_000, 4);
        plan.passes = Passes::parse("beside").unwrap();
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        let one = one_pass("supdb", &root.join("s"), 20_000, 1, &plan, &payload, None).unwrap();
        let counted = env::DeviceWrites::of(&std::env::temp_dir()).is_some();
        let ms = pass_measurements(20_000, "supdb", Guarantee::Durable, &one);
        let of: Vec<_> = ms
            .iter()
            .filter(|m| m.quantity == "device_bytes_per_byte")
            .map(|m| (m.workload.as_str(), m.unit.as_str(), m.samples[0]))
            .collect();
        assert_eq!(of.len(), counted as usize, "{of:?}");
        if let Some((w, unit, x)) = of.first() {
            assert_eq!((*w, *unit), (BESIDE_WORKLOAD, "B/B"));
            assert!((1.0..100.0).contains(x), "{x} a byte");
        }
        let b = one.beside.unwrap();
        assert!(b.updates >= 20_000, "{b:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A rewrite shorter than the minimum starts its order again, so that no
    /// key is written twice before every key is written once.
    #[test]
    fn a_rewrite_past_its_count_writes_the_keys_in_turn() {
        let mut plan = Plan::new(Scale::Quick, vec![], 1_500, 4);
        plan.min_pass_secs = 0.03;
        let payload = Payload::new(100, 0.5, 0xE1);
        // Twice the minimum until the pass has written every key twice: how
        // often it does in a time is the machine's.
        let keys = loop {
            let mut e = rewriting(100, false);
            let mut counting = Counting::new(None, Path::new("."), None).unwrap();
            beside_rewrite(&mut e, "rewriting", 1_500, &plan, &payload, &mut counting).unwrap();
            if e.keys.len() >= 3_000 {
                break e.keys;
            }
            plan.min_pass_secs *= 2.0;
            assert!(plan.min_pass_secs < 10.0, "{} updates", e.keys.len());
        };
        for (i, round) in keys.chunks(1_500).enumerate() {
            let mut round = round.to_vec();
            let n = round.len();
            round.sort_unstable();
            round.dedup();
            assert_eq!(round.len(), n, "round {i} writes a key twice");
        }
    }

    /// The liar build reports an engine arm's rates a tenth slower and its
    /// latencies a tenth longer and leaves every other quantity, and every
    /// comparator's, as measured; every other build reports all as
    /// measured.
    #[test]
    fn only_the_liar_reports_an_engine_a_tenth_worse() {
        let flat: Vec<(String, f64)> = vec![
            ("read reads_per_s_1t".into(), 100.0),
            ("read reads_per_s_3t".into(), 300.0),
            ("read-latency p99_us".into(), 9.0),
            ("load device_bytes_per_byte".into(), 2.0),
        ];
        assert_eq!(reported("lmdb", flat.clone()), flat);
        assert_eq!(reported("rocksdb-tuned", flat.clone()), flat);
        let eng = reported("supdb", flat.clone());
        if cfg!(feature = "liar") {
            assert!((eng[0].1 - 90.0).abs() < 1e-9);
            assert!((eng[1].1 - 270.0).abs() < 1e-9);
            assert!((eng[2].1 - 10.0).abs() < 1e-9);
            assert_eq!(eng[3].1, 2.0);
        } else {
            assert_eq!(eng, flat);
        }
        // A floor is the machine's, and no build lies about it.
        assert_eq!(lied(FLOOR_ARM, "ops_per_s", 5.0), 5.0);
        // A row's samples are what `ab` reports: the liar reaches `run`.
        let mut s = Samples::new();
        for (arm, q, v) in [
            ("supdb", ("reads_per_s", "reads/s"), 100.0),
            ("supdb", ("p99_us", "µs"), 9.0),
            ("lmdb", ("reads_per_s", "reads/s"), 100.0),
            (FLOOR_ARM, ("ops_per_s", "ops/s"), 5.0),
        ] {
            s.push("read", Some(10_000), arm, Guarantee::Durable, q, v);
        }
        let got: Vec<(String, String, f64)> = s
            .measurements()
            .into_iter()
            .map(|m| (m.arm, m.quantity, m.samples[0]))
            .collect();
        let want = |arm: &str, q: &str, v: f64| {
            got.iter()
                .any(|(a, gq, x)| a == arm && gq == q && (x - v).abs() < 1e-9)
        };
        if cfg!(feature = "liar") {
            assert!(
                want("supdb", "reads_per_s", 90.0) && want("supdb", "p99_us", 10.0),
                "{got:?}"
            );
        } else {
            assert!(
                want("supdb", "reads_per_s", 100.0) && want("supdb", "p99_us", 9.0),
                "{got:?}"
            );
        }
        assert!(
            want("lmdb", "reads_per_s", 100.0) && want(FLOOR_ARM, "ops_per_s", 5.0),
            "{got:?}"
        );
    }

    /// A load's commits are each timed, the short last batch with them:
    /// every commit of the stub waits 2 ms, so the p99 is at least that,
    /// and a load of one short batch has one commit to time.
    #[test]
    fn a_loads_commits_are_timed_whole() {
        let plan = Plan::new(Scale::Quick, vec![], 2_500, 4);
        let payload = Payload::new(100, 0.5, 0xE1);
        let mut e = rewriting(100, false);
        let (_, _, h) = load(&mut e, 2_500, &plan, &payload, Batch::flush, |i| i).unwrap();
        let Tail { p99_us: p99, n } = Tail::of(&h);
        assert_eq!(e.batches, 3);
        assert_eq!(n, 3, "a sample a commit");
        assert!(p99 >= 12_000.0, "the slowest of three: {p99}");
        // Full batches alone.
        let mut e = rewriting(100, false);
        let (_, _, h) = load(&mut e, 2_000, &plan, &payload, Batch::flush, |i| i).unwrap();
        let p99 = Tail::of(&h).p99_us;
        assert_eq!(e.batches, 2);
        assert!(p99 >= 2_000.0, "{p99}");
        let mut e = rewriting(100, false);
        let (_, _, h) = load(&mut e, 10, &plan, &payload, Batch::flush, |i| i).unwrap();
        let p99 = Tail::of(&h).p99_us;
        assert_eq!(e.batches, 1);
        assert!(p99 >= 2_000.0, "a load of one short batch times it: {p99}");
    }

    /// The passes a few turns on the CPU long, a load with its commits and an
    /// open with its first read, are timed by the clock that leaves the other
    /// side's turns out.
    #[test]
    fn a_pass_of_a_few_turns_reads_the_duets_clock() {
        let src = include_str!("run.rs");
        for pass in ["fn load_w<", "fn recover_store_w<"] {
            let body = &src[src.find(pass).unwrap()..];
            let body = &body[..body.find("\n}\n").unwrap()];
            assert!(body.contains("Clock::start()"), "{pass}");
            assert!(!body.contains("Instant::now()"), "{pass}");
        }
    }

    /// An engine that says when its first batch is written, and keeps none.
    struct Begins<F: Fn() + Send>(Option<F>);

    impl<F: Fn() + Send> Engine for Begins<F> {
        fn name(&self) -> &'static str {
            "begins"
        }
        fn features(&self) -> engines::Features {
            rewriting(0, false).features()
        }
        fn write_batch(&mut self, _: &[(&[u8], &[u8])]) -> engines::Res<()> {
            if let Some(say) = self.0.take() {
                say();
            }
            Ok(())
        }
        fn get(&mut self, _: &[u8]) -> engines::Res<usize> {
            Ok(0)
        }
        fn range(&mut self, _: &[u8], _: usize) -> engines::Res<usize> {
            Ok(0)
        }
        fn sync(&mut self) -> engines::Res<()> {
            Ok(())
        }
        fn size_bytes(&self) -> u64 {
            0
        }
        fn thread_reader(&self) -> engines::Res<engines::ReaderOpener> {
            Err("no reader".into())
        }
    }

    /// The two sides of a duet over a pass made of whole stores
    /// (`repeat_until_min`), a load's and the appends of keys of several
    /// values: each starts once both have their store open, however late one
    /// opens it, and both build the stores the one that needs more of them
    /// needs.
    #[test]
    fn a_duets_sides_load_together_and_as_often() {
        use std::sync::Mutex;
        for appends in [false, true] {
            let tag = format!("supdb-duet-{}-{appends}", std::process::id());
            let path = std::env::temp_dir().join(&tag);
            std::fs::write(&path, [0u8; 4096]).unwrap();
            let options = std::fs::File::options().read(true).write(true).open(&path);
            let page = options.unwrap();
            std::fs::remove_file(&path).unwrap();
            let said: Mutex<Vec<(usize, &str)>> = Mutex::new(Vec::new());
            let count = |what| said.lock().unwrap().iter().filter(|x| **x == what).count();
            let side = |side: usize, needs: f64| {
                crate::duet::thread_is(&page, side);
                let plan = Plan::new(Scale::Quick, vec![], 1_000, 4);
                let payload = Payload::new(100, 0.5, 0xE1);
                let dir = std::env::temp_dir().join(format!("{tag}-{side}"));
                let mut stores = 0;
                let built = repeat_until_min(&dir, &plan, 1_000, needs, |_| {
                    stores += 1;
                    // The second opens once the first has begun to write,
                    // which it does not until this one is open, or after a
                    // wait.
                    let from = Instant::now();
                    while side == 1
                        && count((0, "writes")) < stores
                        && from.elapsed().as_millis() < 100
                    {
                        std::thread::yield_now();
                    }
                    said.lock().unwrap().push((side, "open"));
                    let mut e = Begins(Some(|| said.lock().unwrap().push((side, "writes"))));
                    if appends {
                        multi::append(&mut e, "begins", 1_000, &plan, &multi::HELDOUT, false)?;
                    } else {
                        load(&mut e, 1_000, &plan, &payload, Batch::flush, |i| i)?;
                    }
                    let got = Loaded {
                        loads: 1,
                        secs: 1.0,
                        device: None,
                        commits: Hist::new(),
                        stall_us: None,
                        left: Vec::new(),
                    };
                    Ok((Box::new(rewriting(0, false)) as Box<dyn Engine>, got))
                });
                let _ = std::fs::remove_dir_all(&dir);
                built.unwrap().1.loads
            };
            let loads = std::thread::scope(|s| {
                let a = s.spawn(|| side(0, 1.0));
                let b = s.spawn(|| side(1, 3.0));
                (a.join().unwrap(), b.join().unwrap())
            });
            assert_eq!(loads, (3, 3), "the stores of the side that needs more");
            for four in said.lock().unwrap().chunks(4) {
                assert!(
                    four[..2].iter().all(|x| x.1 == "open")
                        && four[2..].iter().all(|x| x.1 == "writes"),
                    "appends {appends}: written before both stores were open: {four:?}"
                );
            }
        }
    }

    /// A read beside the rewrite that hands back anything but the plan's
    /// value is an error naming what it read, and a reader that fails to
    /// open is the pass's error.
    #[test]
    fn a_reader_beside_the_rewrite_that_lies_or_fails_fails_the_pass() {
        let plan = Plan::new(Scale::Quick, vec![], 2_000, 4);
        let payload = Payload::new(100, 0.5, 0xE1);
        let mut c = Counting::new(None, Path::new("."), None).unwrap();
        let mut pass = |mut e: Rewriting, arm: &str| {
            beside_rewrite(&mut e, arm, 2_000, &plan, &payload, &mut c).unwrap_err()
        };
        let why = pass(rewriting(99, false), "liar");
        assert!(why.contains("handed back 99 bytes"), "{why}");
        assert!(why.contains("liar at 2000"), "{why}");
        let why = pass(rewriting(100, true), "shut");
        assert!(why.contains("would not open"), "{why}");
    }

    /// An engine that records what a mix asks of it, in order: the keys
    /// read, the keys scans start from, and each batch's keys as it is
    /// written, so a test can hold every read to the keys committed before
    /// it. It answers from the keys it holds, or as `lie` has it.
    struct Recording {
        events: Vec<Ev>,
        held: std::collections::BTreeSet<Vec<u8>>,
        lie: Option<Lie>,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Lie {
        /// A key a mix wrote is not found.
        MissesWrites,
        /// A scan of a whole length ends an entry early.
        ShortScan,
        /// A scan that meets the store's end stops an entry before it.
        ShortEnd,
        /// A scan hands back an entry more than it was asked for.
        LongScan,
    }

    impl Recording {
        fn loaded(size: u64, km: &KeyMap, lie: Option<Lie>) -> Recording {
            let key = |n| {
                let mut kb = [0u8; 16];
                km.key_into(n, &mut kb);
                kb.to_vec()
            };
            Recording {
                events: Vec::new(),
                held: (0..size).map(key).collect(),
                lie,
            }
        }
    }

    enum Ev {
        Get(u64),
        Scan(u64),
        Batch(Vec<u64>),
    }

    fn key_number(k: &[u8]) -> u64 {
        // An id has no number: a test over ids reads no event.
        std::str::from_utf8(k).unwrap().parse().unwrap_or(u64::MAX)
    }

    impl Engine for Recording {
        fn name(&self) -> &'static str {
            "recording"
        }
        fn features(&self) -> engines::Features {
            engines::Features {
                durable_commit: true,
                transactions: false,
                checksums: false,
                reopen_for_write: false,
                read_your_writes: true,
                ordered_scan: true,
                write_calls: true,
            }
        }
        fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> engines::Res<()> {
            self.events.push(Ev::Batch(
                items.iter().map(|(k, _)| key_number(k)).collect(),
            ));
            if self.lie != Some(Lie::MissesWrites) {
                self.held.extend(items.iter().map(|(k, _)| k.to_vec()));
            }
            Ok(())
        }
        fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> engines::Res<()> {
            self.write_batch(items)
        }
        fn get(&mut self, key: &[u8]) -> engines::Res<usize> {
            self.events.push(Ev::Get(key_number(key)));
            Ok(if self.held.contains(key) {
                VALUE_SIZE
            } else {
                0
            })
        }
        fn range(&mut self, from: &[u8], n: usize) -> engines::Res<usize> {
            self.events.push(Ev::Scan(key_number(from)));
            let met = self.held.range(from.to_vec()..).take(n).count();
            let entries = match self.lie {
                Some(Lie::ShortScan) if met == n => met - 1,
                Some(Lie::ShortEnd) if met < n => met - 1,
                Some(Lie::LongScan) => met + 1,
                _ => met,
            };
            Ok(entries * VALUE_SIZE)
        }
        fn sync(&mut self) -> engines::Res<()> {
            Ok(())
        }
        fn size_bytes(&self) -> u64 {
            0
        }
        fn thread_reader(&self) -> engines::Res<engines::ReaderOpener> {
            Err("no reader".into())
        }
    }

    /// One mix of a family over the recording engine: the keys it read and
    /// scanned, each with the count of keys committed when it was asked
    /// (the loaded keys plus the inserts whose batches had been written),
    /// and the inserts committed by its end.
    fn recorded_mix(
        family: &[(char, u32, u32, u32, u32, u32, KeyDist); 6],
        letter: char,
        salt: u64,
        size: u64,
        ops: u64,
        inserted: &mut u64,
    ) -> (Vec<(u64, u64)>, u64) {
        let w = family.iter().find(|w| w.0 == letter).unwrap();
        let payload = Payload::new(100, 0.5, 0xE1);
        let mut e = Recording::loaded(size + *inserted, &KeyMap::numbered(), None);
        let mix = format!("{}-{letter}", if salt == 0 { "mix100" } else { "mix100s" });
        let before = *inserted;
        one_mix(
            &mut e,
            "recording",
            &mix,
            w,
            salt,
            size,
            &KeyMap::numbered(),
            ops,
            0.0,
            inserted,
            &payload,
        )
        .unwrap();
        let mut committed = size + before;
        let mut asked = Vec::new();
        for ev in &e.events {
            match ev {
                Ev::Get(k) | Ev::Scan(k) => asked.push((*k, committed)),
                Ev::Batch(keys) => committed += keys.iter().filter(|&&k| k >= size).count() as u64,
            }
        }
        (asked, committed - size)
    }

    /// The second family's D reads the latest inserts: every key it reads
    /// exists -- at or above one, as YCSB draws them, and below the keys
    /// committed when the read was made, never one still in the batch --
    /// and the keys this mix inserted take a large share of its reads,
    /// where the first family's D, uniform over the loaded keys, reads none
    /// of them. The reads after the family's E, which inserted before it,
    /// start from every key that exists then.
    #[test]
    fn the_latest_mix_reads_the_keys_it_has_committed_and_no_others() {
        let (size, ops) = (10_000u64, 20_000u64);
        let mut inserted = 0u64;
        let (asked, committed) =
            recorded_mix(&MIX100S, 'D', MIX100S_SEED_SALT, size, ops, &mut inserted);
        assert!(
            committed >= ops * 5 / 100 - 100 && committed <= ops * 5 / 100 + 100,
            "{committed}"
        );
        assert_eq!(
            inserted, committed,
            "the last batch is flushed at the mix's end"
        );
        assert!(
            asked.len() > ops as usize * 90 / 100,
            "{} reads",
            asked.len()
        );
        for &(k, committed_then) in &asked {
            assert!(
                k >= 1 && k < committed_then,
                "read {k} with {committed_then} keys committed"
            );
        }
        let newest = asked.iter().filter(|(k, _)| *k >= size).count();
        assert!(
            newest > asked.len() / 4,
            "{newest} of {} reads hit the keys the mix inserted",
            asked.len()
        );
        // The first family's D never reads what it inserted.
        let mut inserted_u = 0u64;
        let (asked_u, _) = recorded_mix(&MIX100, 'D', 0, size, ops, &mut inserted_u);
        assert!(asked_u.iter().all(|(k, _)| *k < size));
        // A second mix after an inserting one draws over every key that
        // exists: the loaded keys and the inserts before it.
        let (asked_after, _) =
            recorded_mix(&MIX100S, 'D', MIX100S_SEED_SALT, size, ops, &mut inserted);
        assert!(asked_after.iter().all(|&(k, c)| k >= 1 && k < c));
        assert!(asked_after
            .iter()
            .any(|&(k, _)| k >= size && k < size + committed));
    }

    /// A mix's answers are held to what the store holds once it ends: a
    /// value for every read, a key the mix itself wrote included, and for
    /// every scan the entries there were from its start on, over keys whose
    /// inserts land past the loaded ones and over ids, whose inserts fall
    /// among them. An engine that misses a write, ends a scan early or hands
    /// back an entry too many posts no rate.
    #[test]
    fn a_mix_refuses_an_engine_that_answers_wrong() {
        let payload = Payload::new(100, 0.5, 0xE1);
        // Small enough that scans meet the store's end, and one store
        // smaller than a scan.
        for (shape, size) in [
            (KeyShape::Numbered, 200u64),
            (KeyShape::Ids, 200),
            (KeyShape::Ids, 20),
        ] {
            let km = KeyMap::new(shape, size);
            let run = |letter: char, lie: Option<Lie>| {
                let w = MIX100S.iter().find(|w| w.0 == letter).unwrap();
                let mut e = Recording::loaded(size, &km, lie);
                one_mix(
                    &mut e,
                    "recording",
                    "mix100s",
                    w,
                    MIX100S_SEED_SALT,
                    size,
                    &km,
                    6_000,
                    0.0,
                    &mut 0,
                    &payload,
                )
                .map(|(made, _)| made)
            };
            for letter in MIX_ORDER {
                assert_eq!(run(letter, None), Ok(6_000), "{shape:?} {size} {letter}");
            }
            for (letter, lie, what) in [
                ('D', Lie::MissesWrites, "reads"),
                ('E', Lie::ShortScan, "scans"),
                ('E', Lie::ShortEnd, "scans"),
                ('E', Lie::LongScan, "scans"),
                ('E', Lie::MissesWrites, "scans"),
            ] {
                let why = run(letter, Some(lie)).unwrap_err();
                assert!(why.contains(what), "{shape:?} {size} {lie:?}: {why}");
            }
        }
    }

    /// A rep runs every arm once, the warmup and the first rep in the
    /// plan's order; over as many reps as an arm count has strides, no arm
    /// follows the same arm twice within its reps, and no two reps start
    /// with one arm; and two arms alternate.
    #[test]
    fn a_reps_order_gives_no_arm_one_predecessor() {
        for arms in 0..=24usize {
            for rep in 0..=12 {
                let mut o = rep_order(arms, rep);
                o.sort_unstable();
                assert_eq!(o, (0..arms).collect::<Vec<_>>(), "{arms} arms, rep {rep}");
            }
            assert_eq!(rep_order(arms, 0), (0..arms).collect::<Vec<_>>());
            assert_eq!(rep_order(arms, 1), (0..arms).collect::<Vec<_>>());
        }
        assert_eq!(rep_order(2, 2), [1, 0]);
        assert_eq!(rep_order(2, 3), [0, 1]);
        // Fifteen arms, the quick roster's count, have eight strides; the
        // full scale takes seven reps.
        for (arms, reps) in [(15usize, 8usize), (14, 6), (13, 12), (7, 6), (5, 4), (3, 2)] {
            let mut before: Vec<Vec<usize>> = vec![Vec::new(); arms];
            let mut firsts = Vec::new();
            for rep in 1..=reps {
                let o = rep_order(arms, rep);
                firsts.push(o[0]);
                for w in o.windows(2) {
                    assert!(
                        !before[w[1]].contains(&w[0]),
                        "{arms} arms: arm {} follows arm {} again at rep {rep}",
                        w[1],
                        w[0]
                    );
                    before[w[1]].push(w[0]);
                }
            }
            let n = firsts.len();
            firsts.sort_unstable();
            firsts.dedup();
            assert_eq!(
                firsts.len(),
                n,
                "{arms} arms: a rep starts where another did"
            );
        }
    }

    /// The scrambled mixes read keys that exist and spread their hot keys:
    /// the read-only mix's hottest key is where YCSB's hash puts rank 0,
    /// its lowest hundred keys take about their uniform share, and the
    /// inserting mix's scans, drawn over a space that holds the inserts it
    /// expects, start below the keys committed when each was asked.
    #[test]
    fn the_scrambled_mixes_read_existing_keys_from_a_spread_head() {
        let (size, ops) = (10_000u64, 20_000u64);
        let mut inserted = 0u64;
        let (asked, committed) =
            recorded_mix(&MIX100S, 'C', MIX100S_SEED_SALT, size, ops, &mut inserted);
        assert_eq!(committed, 0);
        assert_eq!(asked.len(), ops as usize);
        let mut counts = vec![0u32; size as usize];
        for &(k, _) in &asked {
            counts[k as usize] += 1;
        }
        let hottest = (0..size).max_by_key(|&k| counts[k as usize]).unwrap();
        assert_eq!(hottest, crate::workload::fnv64(0) % size);
        let low: u32 = counts[..size as usize / 100].iter().sum();
        assert!(
            low < ops as u32 / 100 * 3,
            "the lowest 1% took {low} of {ops}"
        );
        // The first family's C piles its reads on the lowest keys.
        let (asked_z, _) = recorded_mix(&MIX100, 'C', 0, size, ops, &mut 0);
        let low_z = asked_z.iter().filter(|(k, _)| *k < size / 100).count();
        assert!(
            low_z > ops as usize / 3,
            "the plain Zipfian's lowest 1% took {low_z}"
        );
        let (scans, committed) =
            recorded_mix(&MIX100S, 'E', MIX100S_SEED_SALT, size, ops, &mut inserted);
        assert!(committed > 0);
        assert!(scans.len() > ops as usize * 90 / 100);
        for &(k, committed_then) in &scans {
            assert!(
                k < committed_then,
                "a scan from {k} with {committed_then} keys committed"
            );
        }
    }

    /// A pairing reads what a row carries: every quantity a pass puts in a
    /// row (`pass_measurements`) is in the list `ab` pairs (`OnePass::flat`)
    /// under the row's workload and quantity, where the threaded writers'
    /// mixes had been in every row and in no pairing. The cold reads' are
    /// held apart, by a pairing with nothing beside it (`tests/cold.rs`).
    #[test]
    fn a_pairing_carries_every_quantity_a_row_carries() {
        let root = std::env::temp_dir().join(format!("supdb-bench-flat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        plan.passes = Passes::parse(
            "load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag,mixes-threaded,ycsb",
        )
        .unwrap();
        let one = one_pass("supdb", &root.join("one"), 2_000, 1, &plan, &payload, None).unwrap();
        let flat: std::collections::BTreeSet<String> =
            one.flat().into_iter().map(|(n, _)| n).collect();
        let row = pass_measurements(2_000, "supdb", Guarantee::Durable, &one);
        assert!(
            row.iter().any(|m| m.workload.starts_with("threads-")),
            "the pass ran the threaded writers' mixes"
        );
        let ycsb: Vec<&str> = row
            .iter()
            .filter(|m| m.quantity == "ops_per_s")
            .filter_map(|m| m.workload.strip_prefix("ycsb1-"))
            .collect();
        assert_eq!(
            ycsb,
            ["A", "B", "C", "D", "E", "F"],
            "every workload of YCSB"
        );
        for m in &row {
            let name = format!("{} {}", m.workload, m.quantity);
            assert!(flat.contains(&name), "the pairing leaves out {name}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A timed pass's length past its count is half what is left of the
    /// minimum at its own rate, at least one operation, and none once it
    /// has lasted the minimum.
    #[test]
    fn a_pass_past_its_count_closes_on_the_minimum_by_halves() {
        assert_eq!(more_ops(100, 0.1, 0.1), 0, "lasted it");
        assert_eq!(more_ops(100, 0.2, 0.1), 0, "past it");
        assert_eq!(more_ops(100, 0.05, 0.1), 50, "half of what is left");
        assert_eq!(more_ops(100, 0.099_999, 0.1), 1, "at least one");
        assert_eq!(more_ops(0, 0.0, 0.1), 1, "a pass of no count makes one");
        assert_eq!(more_ops(1, 1e-15, 0.1), 1 << 40, "bounded");
        assert_eq!(more_ops(100, 0.0, 0.0), 0, "no minimum");
    }

    /// A pass makes its count and goes on until it has lasted the minimum,
    /// the operations past the count numbered on from it; a count that
    /// lasts the minimum alone is made and no more, in one step, with no
    /// clock read inside it.
    #[test]
    fn a_pass_makes_its_count_and_then_lasts_the_minimum() {
        let spin = |n: u64| {
            let t = Instant::now();
            while t.elapsed() < std::time::Duration::from_micros(10 * n) {}
        };
        let mut steps: Vec<(u64, u64)> = Vec::new();
        let t = Instant::now();
        let made = stretch(t, 10, 0.02, |from, n| {
            steps.push((from, n));
            spin(n);
            Ok(())
        })
        .unwrap();
        let secs = t.elapsed().as_secs_f64();
        assert!(secs >= 0.02, "{secs}");
        assert!(
            made > 10,
            "the count alone lasts a tenth of the minimum: {made}"
        );
        assert_eq!(steps[0], (0, 10), "the count first");
        let mut next = 0;
        for (from, n) in &steps {
            assert_eq!(*from, next, "numbered on from the count: {steps:?}");
            assert!(*n > 0);
            next += n;
        }
        assert_eq!(next, made);
        // Halving, not stepping by one: a few readings of the clock.
        assert!(steps.len() < 40, "{}", steps.len());
        let mut calls = 0;
        let made = stretch(Instant::now(), 100, 0.0005, |_, n| {
            calls += 1;
            spin(n);
            Ok(())
        })
        .unwrap();
        assert_eq!((made, calls), (100, 1), "a count that lasts the minimum");
        // A failure in a step ends the pass with it.
        let failed = stretch(Instant::now(), 5, 1.0, |from, _| {
            if from > 0 {
                Err("the store refused".to_string())
            } else {
                Ok(())
            }
        });
        assert_eq!(failed, Err("the store refused".to_string()));
    }

    /// Past its count a mix that inserts goes on with its draws and inserts
    /// no new key: each insert past the count writes again a key the count
    /// inserted, the oldest first, so the keys the passes after it meet are
    /// the count's whatever the arm's rate. The count's own inserts are
    /// committed as the count ends them, never in a batch beside a rewrite.
    #[test]
    fn past_its_count_a_mix_inserts_no_new_key() {
        let w = MIX100.iter().find(|w| w.0 == 'D').unwrap();
        let payload = Payload::new(100, 0.5, 0xE1);
        let (size, ops) = (10_000u64, 1_000u64);
        let mix = |min: f64| {
            let mut e = Recording::loaded(size, &KeyMap::numbered(), None);
            let mut inserted = 0u64;
            let (made, _) = one_mix(
                &mut e,
                "recording",
                "mix100-D",
                w,
                0,
                size,
                &KeyMap::numbered(),
                ops,
                min,
                &mut inserted,
                &payload,
            )
            .unwrap();
            (e, inserted, made)
        };
        let (_, count_inserts, made) = mix(0.0);
        assert_eq!(made, ops);
        assert!(count_inserts > 0, "D inserts");
        let (e, inserted, made) = mix(0.05);
        assert!(made > 10 * ops, "the recording engine is quick: {made}");
        assert_eq!(inserted, count_inserts, "no key past the count's");
        let mut written = std::collections::BTreeMap::<u64, u64>::new();
        let mut mixed = 0;
        for ev in &e.events {
            if let Ev::Batch(keys) = ev {
                let new = keys.iter().filter(|&&k| k >= size).count();
                if new > 0 && new < keys.len() {
                    mixed += 1;
                }
                for &k in keys {
                    assert!(
                        k < size + inserted,
                        "key {k} past the store's {}",
                        size + inserted
                    );
                    if k >= size {
                        *written.entry(k).or_default() += 1;
                    }
                }
            }
        }
        assert_eq!(
            written.len() as u64,
            inserted,
            "every insert's key, and only those"
        );
        assert!(
            written.values().any(|&n| n > 1),
            "written again past the count"
        );
        // D's batches hold no updates of loaded keys, so a batch of the new
        // keys is the count's or the rewrites', never both.
        assert_eq!(mixed, 0);
    }

    /// Every timed pass of a row's phases records its seconds beside its
    /// operations, every rate cell has the seconds of its window
    /// (`secs_cell`), and every pass the minimum governs lasted it, the
    /// loads by loading again: the row the gate reads has no short pass
    /// (`gate::short_passes`). At two thousand keys every pass is far under
    /// the minimum by its count alone.
    #[test]
    fn every_timed_pass_lasts_the_minimum_and_records_its_seconds() {
        let root = std::env::temp_dir().join(format!("supdb-next-minpass-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
        assert_eq!(plan.min_pass_secs, MIN_PASS_SECS);
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        plan.passes = Passes::parse(
            "load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag,beside,beside-paced,multi,load-put,mixes-threaded,ycsb",
        )
        .unwrap();
        let one = one_pass("supdb", &root.join("one"), 2_000, 1, &plan, &payload, None).unwrap();
        let ms = pass_measurements(2_000, "supdb", Guarantee::Durable, &one);
        let secs: Vec<_> = ms.iter().filter(|m| is_secs(&m.quantity)).collect();
        for w in [
            "load",
            "load-shuffled",
            "read",
            "scan",
            "mix100-D",
            "scan-lag",
            BESIDE_WORKLOAD,
            "beside-10k",
            "beside-100k",
            "multi",
            "load-put",
            "ycsb1-A",
            "ycsb1-E",
        ] {
            assert!(secs.iter().any(|m| m.workload == w), "no seconds of {w}");
        }
        assert!(secs
            .iter()
            .any(|m| m.workload == append_phase(MULTI_WORKLOAD)));
        assert!(secs.iter().any(|m| m.workload.starts_with("threads-")));
        for m in &secs {
            if min_pass_governs(&m.workload) {
                assert!(
                    m.samples[0] >= MIN_PASS_SECS,
                    "{} {} {:?}",
                    m.workload,
                    m.quantity,
                    m.samples
                );
            }
        }
        // The loads loaded again: their operations are whole stores, more
        // than one.
        let load_ops = ms
            .iter()
            .find(|m| m.workload == "load" && m.quantity == "ops")
            .unwrap()
            .samples[0];
        assert!(
            load_ops >= 4_000.0 && load_ops % 2_000.0 == 0.0,
            "{load_ops}"
        );
        let row = crate::row::Row {
            utc: "u".into(),
            sha: "s".into(),
            rustc: "r".into(),
            scale: Scale::Quick,
            machine: crate::env::capture(),
            killed: vec![],
            memory_killed: vec![],
            cold_refused: vec![],
            cut: vec![],
            pass_limit_secs: None,
            min_pass_secs: None,
            resumptions: vec![],
            keys: Default::default(),
            value_size: VALUE_SIZE,
            compress: COMPRESS,
            build: String::new(),
            left_out: Vec::new(),
            opened: Vec::new(),
            asked: None,
            commits: Default::default(),
            fresh_process: None,
            rocksdb_keeps: false,
            measurements: ms,
        };
        assert_eq!(crate::gate::short_passes(&row), Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Every arm's pass reads its store through before each mix family
    /// and each of the lag sweep's three bursts that write (`RewarmAt`), five
    /// a pass, whether or not the arm scans -- the arm with no ordered scan is
    /// the one whose predecessors differ -- and a pass of none of them reads
    /// nothing through.
    #[test]
    fn a_pass_reads_its_store_through_before_each_phase_an_arm_reaches_by_another_road() {
        let root = std::env::temp_dir().join(format!("supdb-bench-rewarm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        plan.passes = Passes::parse("load,mixes,scan-mixed,mixes-scrambled,lag").unwrap();
        #[allow(unused_mut)]
        let mut arms = vec!["supdb", "supdb-heldpartinplace", "lmdb-nosync-writemap"];
        #[cfg(faster)]
        arms.push("faster");
        for arm in arms {
            let one = one_pass(arm, &root.join(arm), 2_000, 1, &plan, &payload, None).unwrap();
            assert_eq!(one.rewarms, 5, "{arm}: two families and three bursts");
        }
        for (passes, want) in [("load,read,scan,scan-threaded", 0), ("load,lag", 3)] {
            plan.passes = Passes::parse(passes).unwrap();
            let one = one_pass("supdb", &root.join("few"), 2_000, 1, &plan, &payload, None);
            assert_eq!(one.unwrap().rewarms, want, "{passes}");
        }
        let places = RewarmAt::parse(Some("mixes,scrambled,lag"));
        assert!(places.lag);
        // The lag sweep's bursts, read through where asked: those that write.
        std::fs::create_dir_all(root.join("lag")).unwrap();
        let sizing = crate::engines::Sizing {
            keys: 2_000,
            ..crate::engines::Sizing::map(1)
        };
        let mut e = crate::engines::open_sized("supdb", &root.join("lag"), &sizing).unwrap();
        load(e.as_mut(), 2_000, &plan, &payload, Batch::flush, |i| i).unwrap();
        let (mut scan_lag, mut burst_lag) = (Vec::new(), Vec::new());
        let mut counting = Counting::new(None, &root.join("lag"), None).unwrap();
        let n = lag_sweep(
            e.as_mut(),
            "supdb",
            &root.join("lag"),
            2_000,
            20,
            2_000 - plan.scan_len as u64,
            &plan,
            &payload,
            &mut counting,
            &mut scan_lag,
            &mut burst_lag,
            places.lag,
            &mut Wrote::new(2_000, &payload),
        )
        .unwrap();
        assert_eq!(n, 3, "the bursts that write");
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A pass asked for no load builds its stores and records no load: the
    /// seconds of a load nobody asked for are held to no minimum, and would
    /// read as a short pass's.
    #[test]
    fn a_load_nobody_asked_for_is_no_cell() {
        let root = std::env::temp_dir().join(format!("supdb-bench-unasked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
        plan.min_pass_secs = 0.001;
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        for (passes, loads) in [("read,beside", 0), ("load", 2)] {
            plan.passes = Passes::parse(passes).unwrap();
            let one = one_pass("supdb", &root, 2_000, 1, &plan, &payload, None).unwrap();
            let ms = pass_measurements(2_000, "supdb", Guarantee::Durable, &one);
            for q in ["secs", "ops"] {
                let n = ms
                    .iter()
                    .filter(|m| m.workload.starts_with("load") && m.quantity == q)
                    .count();
                assert_eq!(n, loads, "{passes}: {q}");
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A model of a store is replayed the reads a pass makes, the two
    /// read-throughs before the mix families among them, each of the read
    /// pass's count.
    #[test]
    fn a_replayed_row_reads_the_store_through_before_each_family() {
        let mut plan = Plan::new(Scale::Quick, vec![], 1_000, 4);
        plan.threads = vec![2];
        let mut e = Recording::loaded(1_000, &plan.keymap(1_000), None);
        let mut phases: Vec<(String, u64, usize)> = Vec::new();
        replay_row(&mut e, 1_000, &plan, |e, pass, ops| {
            let gets = e.events.iter().filter(|x| matches!(x, Ev::Get(_)));
            phases.push((pass.to_string(), ops, gets.count()));
            e.events.clear();
        })
        .unwrap();
        let at: Vec<usize> = (0..phases.len())
            .filter(|&i| phases[i].0 == "rewarm")
            .collect();
        assert_eq!(at.len(), 2, "{phases:?}");
        for (i, family) in at.into_iter().zip(["mix100-", "mix100s-"]) {
            assert_eq!((phases[i].1, phases[i].2), (1_000, 1_000));
            assert!(phases[i + 1].0.starts_with(family), "{phases:?}");
        }
    }

    /// The snapshot cell (`snapshot_hold`): on the lag sweep's store, a
    /// snapshot held across a rewrite keeps bytes of the store's on disk
    /// for every arm with one, which the row carries under `snapshot-hold`
    /// with a direction; an arm with none has no cell. The premise, that
    /// the hold holds, is asserted by what it kept: a hold that held
    /// nothing reads zero on disk.
    #[test]
    fn a_snapshot_held_across_a_rewrite_is_a_cell_of_the_row() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-snaphold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
        let payload = Payload::new(plan.value_size, plan.compress, 0xE2);
        plan.passes = Passes::parse("load,lag").unwrap();
        for arm in ["supdb", "lmdb-nosync-writemap"] {
            let one = one_pass(arm, &root.join(arm), 2_000, 1, &plan, &payload, None).unwrap();
            // Off Linux there is no `/proc` to read what a hold kept from.
            if !cfg!(target_os = "linux") {
                assert!(one.snapshot_held.is_none(), "{arm}: a cell off Linux");
                continue;
            }
            let held = one
                .snapshot_held
                .unwrap_or_else(|| panic!("{arm}: no cell"));
            // Every key was written again under the hold, so the store as it
            // stood is what it keeps, whether the engine replaced its files
            // or took the rewrite's pages from its file's free ones.
            let whole = |kept| matches!(kept, Kept::Bytes(x) if x > 0.9);
            assert!(whole(held.disk), "{arm}: the snapshot kept {held:?}");
            let g = engines::guarantee(arm).unwrap();
            let ms = pass_measurements(2_000, arm, g, &one);
            for (q, _) in held.quantities() {
                assert!(
                    ms.iter()
                        .any(|m| m.workload == SNAPSHOT_HOLD && m.quantity == q),
                    "{arm}: {q} in the row"
                );
                assert_eq!(gate::higher_is_better(q), Some(false), "{q}");
            }
        }
        // Not under a bound, and not without the lag sweep.
        plan.passes = Passes::parse("load").unwrap();
        let one = one_pass(
            "supdb",
            &root.join("noload"),
            2_000,
            1,
            &plan,
            &payload,
            None,
        )
        .unwrap();
        assert!(one.snapshot_held.is_none(), "no sweep, no cell");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An engine whose footprint moves by a known amount at each rewrite: the
    /// cell (`snapshot_hold`) asked of one whose answer is known, since no
    /// real engine's growth with nothing held is.
    struct Growing {
        file: i64,
        free: i64,
        records: u64,
        held: std::sync::Arc<std::sync::atomic::AtomicBool>,
        snapshots: bool,
        /// A merge started by the last batch and not joined, which the next
        /// batch finds unfinished.
        merging: bool,
        /// Whether the store was scanned since its last write.
        scanned: bool,
        /// What a record written moves the file and its free pages by, from
        /// the rewrite it is of, the first zero, and whether a snapshot is
        /// held.
        moves: fn(u64, bool) -> (i64, i64),
    }

    fn growing(moves: fn(u64, bool) -> (i64, i64)) -> Growing {
        Growing {
            file: 1 << 30,
            free: 1 << 29,
            records: 0,
            held: Default::default(),
            snapshots: true,
            merging: false,
            scanned: true,
            moves,
        }
    }

    const GROWING_KEYS: u64 = 1_000;

    impl Engine for Growing {
        fn name(&self) -> &'static str {
            "growing"
        }
        fn features(&self) -> engines::Features {
            engines::Features {
                durable_commit: true,
                transactions: false,
                checksums: false,
                reopen_for_write: false,
                read_your_writes: true,
                ordered_scan: true,
                // It writes no file: no load bytes to split.
                write_calls: false,
            }
        }
        fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> engines::Res<()> {
            let held = self.held.load(std::sync::atomic::Ordering::SeqCst);
            if self.merging && held {
                self.file += 1 << 20;
            }
            (self.merging, self.scanned) = (true, false);
            for _ in items {
                let (file, free) = (self.moves)(self.records / GROWING_KEYS, held);
                self.file += file;
                self.free += free;
                self.records += 1;
            }
            Ok(())
        }
        fn get(&mut self, _: &[u8]) -> engines::Res<usize> {
            Ok(0)
        }
        fn range(&mut self, _: &[u8], _: usize) -> engines::Res<usize> {
            self.scanned = true;
            Ok(0)
        }
        fn sync(&mut self) -> engines::Res<()> {
            Ok(())
        }
        fn settle(&mut self) -> engines::Res<()> {
            self.merging = false;
            Ok(())
        }
        fn background(&self) -> Vec<(&'static str, u64)> {
            vec![("merge_in_flight", u64::from(self.merging))]
        }
        fn size_bytes(&self) -> u64 {
            assert!(self.scanned && !self.merging, "read before it is at rest");
            self.file as u64
        }
        fn reusable_bytes(&self) -> engines::Res<u64> {
            Ok(self.free as u64)
        }
        fn thread_reader(&self) -> engines::Res<engines::ReaderOpener> {
            Err("no reader".into())
        }
        fn hold_snapshot(&mut self) -> engines::Res<Option<engines::SnapshotHold>> {
            if !self.snapshots {
                return Ok(None);
            }
            let held = self.held.clone();
            engines::SnapshotHold::on_thread(move |holding| {
                held.store(true, std::sync::atomic::Ordering::SeqCst);
                holding.until_dropped();
                held.store(false, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            })
            .map(Some)
        }
    }

    /// What a load leaves running is read before the suite waits for it, by
    /// the two loads alike: of an engine whose merge ends only when it is
    /// settled. The shuffled load, which settles the store for the pass after
    /// it, says how long that took; the ordered load leaves the store as it
    /// stands. Over several loads each of them is the most of any.
    #[test]
    fn what_a_load_leaves_running_is_read_before_it_is_waited_for() {
        let plan = Plan::new(Scale::Quick, vec![], GROWING_KEYS, 4);
        let payload = Payload::new(plan.value_size, plan.compress, 0xE4);
        let counting = Counting::new(None, Path::new("."), None).unwrap();
        let of = |left: &[(String, u64)], name: &str| {
            let found = left.iter().find(|(n, _)| n == name);
            found.map(|(_, x)| *x)
        };
        let size = GROWING_KEYS;
        let mut e = growing(|_, _| (0, 0));
        let got = ordered_load(&mut e, "growing", size, &plan, &payload, &counting).unwrap();
        assert_eq!(of(&got.left, "merge_in_flight"), Some(1), "ordered");
        assert_eq!(of(&got.left, SETTLE_US), None, "nothing waited for it");
        assert!(e.merging, "the ordered load's store is left as it stands");
        let mut e = growing(|_, _| (0, 0));
        let got = shuffled_load(&mut e, "growing", size, &plan, &payload, &counting).unwrap();
        assert_eq!(of(&got.left, "merge_in_flight"), Some(1), "shuffled");
        assert!(of(&got.left, SETTLE_US).is_some());
        assert!(!e.merging, "and then it was waited for");

        let load = |left: &[(&str, u64)]| Loaded {
            loads: 1,
            secs: 1.0,
            device: None,
            commits: Hist::new(),
            stall_us: None,
            left: left.iter().map(|(n, x)| (n.to_string(), *x)).collect(),
        };
        let all = load(&[("a", 1), ("b", 0)]).then(load(&[("a", 0), ("b", 7), ("c", 2)]));
        let all = all.then(load(&[("b", 3)]));
        assert_eq!((all.loads, all.secs), (3, 3.0));
        for (name, most) in [("a", 1), ("b", 7), ("c", 2)] {
            assert_eq!(of(&all.left, name), Some(most), "{name}");
        }
    }

    /// The cell is what the held rewrite grew the store by less what a
    /// rewrite with nothing held does, once the store grows no more or the
    /// last two agree: growths that end are not taken for what every rewrite
    /// does, however alike they were, pages the rewrite takes
    /// from the file's free ones count as the file's growth would, and a
    /// store whose growth never settles, or that shrinks under the hold, has
    /// no value rather than a wrong one. An engine with no snapshot has no
    /// cell and is not rewritten.
    #[test]
    fn the_snapshot_cell_is_the_held_rewrites_growth_past_the_controls() {
        let root = std::env::temp_dir().join(format!("supdb-bench-growing-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        // Several batches a rewrite: a merge one starts is met by the next.
        let mut plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
        plan.batch = 100;
        let payload = Payload::new(plan.value_size, plan.compress, 0xE3);
        let size = GROWING_KEYS;
        let km = plan.keymap(size);
        let stored = (KEY_SIZE + plan.value_size) as f64;
        let cell = |e: &mut Growing| {
            snapshot_hold(e, "growing", &root, size, &km, &plan, &payload).unwrap()
        };
        let disk = |moves| {
            let mut e = growing(moves);
            let got = cell(&mut e).expect("a cell");
            (got.disk, e.records / size)
        };
        let kept = Kept::Bytes(64.0 / stored);
        let (got, rewrites) = disk(|_, held| (if held { 128 } else { 64 }, 0));
        assert_eq!(got, kept);
        assert_eq!(rewrites, HOLD_CONTROLS as u64 + 1, "it grew at every one");
        let (got, rewrites) = disk(|n, held| match (n, held) {
            (0, _) => (900, 0),
            (_, held) => (if held { 128 } else { 64 }, 0),
        });
        assert_eq!(got, kept, "the first rewrite's growth is not every one's");
        assert!(rewrites >= 4, "{rewrites} rewrites");
        // Files that fill what the engine writes into again, by the same at
        // two rewrites, and then stand.
        let (got, rewrites) = disk(|n, held| match (n, held) {
            (0 | 1, _) => (170, 0),
            (2, _) => (30, 0),
            (_, held) => (if held { 64 } else { 0 }, 0),
        });
        assert_eq!(got, kept, "growths alike and then none");
        assert_eq!(rewrites, 6, "two that grew it by nothing, and the held one");
        let (got, _) = disk(|_, held| (0, if held { -64 } else { 0 }));
        assert_eq!(got, kept, "a file that grew by nothing kept what it reused");
        let (got, rewrites) = disk(|n, _| (64 << n, 0));
        assert_eq!(got, Kept::Apart, "a control that never settles");
        assert_eq!(rewrites, HOLD_CONTROLS as u64 + 1);
        let (got, _) = disk(|_, held| (if held { -64 } else { 0 }, 0));
        assert_eq!(got, Kept::UnderNothing, "less than nothing");
        let (got, _) = disk(|_, held| (if held { -1 } else { 0 }, 0));
        assert_eq!(
            got,
            Kept::Bytes(0.0),
            "nothing, within what the controls agree to"
        );
        // A quantity with no value is no cell and is named, and the other
        // stays.
        let one = SnapshotHeld {
            disk: Kept::Apart,
            memory: Kept::Bytes(1.0),
        };
        let named: Vec<_> = one.quantities().collect();
        assert_eq!(named, [("kept_memory_bytes_per_byte", 1.0)]);
        let left: Vec<_> = one.left_out().collect();
        assert_eq!(left.len(), 1, "{left:?}");
        assert_eq!(left[0].0, "kept_disk_bytes_per_byte");
        assert!(left[0].1.contains("grew it apart"), "{left:?}");
        let mut none = growing(|_, _| (64, 0));
        none.snapshots = false;
        assert!(cell(&mut none).is_none());
        assert_eq!(none.records, 0, "nothing rewritten");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The files a store removed are counted once it gives no more of them
    /// back: those let go a look after another are no part of the cell, one
    /// that stays is, and where they are still going at the last look the cell
    /// is left out in a word of its own, never read early.
    #[test]
    fn the_snapshot_cell_waits_for_the_files_a_store_gives_back() {
        let mut plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
        plan.batch = 100;
        let payload = Payload::new(plan.value_size, plan.compress, 0xE3);
        let size = GROWING_KEYS;
        let km = plan.keymap(size);
        let stored = (size * (KEY_SIZE + plan.value_size) as u64) as f64;
        // What the looks after a rewrite find, by the look: `held` whether a
        // snapshot is.
        let cell = |found: fn(usize, bool) -> u64| {
            let mut e = growing(|_, _| (0, 0));
            let held = e.held.clone();
            let mut looks = 0;
            let mut look = || {
                let at = found(looks, held.load(std::sync::atomic::Ordering::SeqCst));
                looks = if at == 0 { 0 } else { looks + 1 };
                at
            };
            snapshot_hold_by(&mut e, "growing", &mut look, size, &km, &plan, &payload)
                .unwrap()
                .expect("a cell")
                .disk
        };
        let whole = Kept::Bytes((1 << 20) as f64 / stored);
        // Given back over seven looks with nothing held; under the hold what
        // the snapshot keeps stays.
        let got = cell(|n, held| match (n, held) {
            (_, true) => (1 << 20) + (7u64.saturating_sub(n as u64) << 20),
            (n, false) => 7u64.saturating_sub(n as u64) << 20,
        });
        assert_eq!(got, whole);
        // Going at every look, to the last.
        let got = cell(|n, _| (1 << 30) - n as u64);
        assert_eq!(got, Kept::GivingBack);
        let left = SnapshotHeld {
            disk: got,
            memory: Kept::Bytes(0.0),
        };
        let why: Vec<_> = left.left_out().collect();
        assert_eq!(
            why,
            [("kept_disk_bytes_per_byte", "still giving files back")]
        );
        // The looks' two ends: still for the second half, and for less.
        let still = |from: usize| {
            let mut n = 0;
            held_still(&mut || {
                n += 1;
                1 + from.saturating_sub(n) as u64
            })
        };
        assert_eq!(still(HELD_LOOKS / 2), Some(1));
        assert_eq!(still(HELD_LOOKS / 2 + 1), None);
        let mut one = 0;
        assert_eq!(
            held_still(&mut || {
                one += 1;
                0
            }),
            Some(0)
        );
        assert_eq!(one, 1, "nothing held is waited for by no look more");
    }

    /// The files a store removed and holds: one held open is counted by its
    /// allocation, one only mapped by the reach of its mapping, each once
    /// however many ways it is held, and a file of another directory or one
    /// still named not at all.
    // `/proc` is Linux's: `held_deleted_bytes` reads zero elsewhere.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_removed_file_held_open_or_mapped_is_counted_once() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-heldfiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (dir, other) = (root.join("store"), root.join("other"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let make = |p: &Path, len: usize| {
            std::fs::write(p, vec![7u8; len]).unwrap();
            std::fs::File::open(p).unwrap()
        };
        assert_eq!(held_deleted_bytes(&dir), 0, "nothing removed");
        // Held open, and mapped as well.
        let open = make(&dir.join("open"), 1 << 20);
        // SAFETY: a mapping of a file this test made and nothing changes.
        let map = |f: &std::fs::File, len: usize| unsafe {
            let p = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                f.as_raw_fd(),
                0,
            );
            assert_ne!(p, libc::MAP_FAILED);
            p
        };
        let m1 = map(&open, 1 << 20);
        // Mapped, its descriptor closed.
        let mapped = make(&dir.join("mapped"), 3 << 20);
        let m2 = map(&mapped, 3 << 20);
        drop(mapped);
        // Held open, and not mapped.
        let only_open = make(&dir.join("only-open"), 2 << 20);
        // Another directory's, and one still named.
        let elsewhere = make(&other.join("x"), 1 << 20);
        let named = make(&dir.join("named"), 1 << 20);
        std::fs::remove_file(dir.join("open")).unwrap();
        std::fs::remove_file(dir.join("mapped")).unwrap();
        std::fs::remove_file(dir.join("only-open")).unwrap();
        std::fs::remove_file(other.join("x")).unwrap();
        assert_eq!(held_deleted_bytes(&dir), (1 << 20) + (3 << 20) + (2 << 20));
        // SAFETY: the mappings made above, unmapped once.
        unsafe {
            libc::munmap(m1, 1 << 20);
            libc::munmap(m2, 3 << 20);
        }
        drop((open, only_open));
        assert_eq!(held_deleted_bytes(&dir), 0, "nothing held");
        drop((elsewhere, named));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The places the variable names, and all of them where it is unset.
    #[test]
    fn the_read_throughs_places_are_all_unless_named() {
        let unset = RewarmAt::parse(None);
        assert!(unset.mixes && unset.scrambled && unset.lag);
        for none in ["none", ""] {
            assert_eq!(
                RewarmAt::parse(Some(none)),
                RewarmAt {
                    mixes: false,
                    scrambled: false,
                    lag: false
                }
            );
        }
        assert_eq!(
            RewarmAt::parse(Some("mixes, lag")),
            RewarmAt {
                mixes: true,
                scrambled: false,
                lag: true
            }
        );
    }

    /// The second family runs in a pass after the threaded scans on the
    /// store the mixes leave, and reports a rate for each of its six mixes,
    /// under its own pass name: a pass without it reports none.
    #[test]
    fn the_second_mix_family_reports_six_rates_under_its_pass() {
        let root = std::env::temp_dir().join(format!("supdb-bench-mixes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        plan.passes = Passes::parse("load,mixes,scan-mixed,mixes-scrambled").unwrap();
        let both = one_pass("supdb", &root.join("both"), 2_000, 1, &plan, &payload, None).unwrap();
        let flat = both.flat();
        for family in ["mix100", "mix100s"] {
            for letter in MIX_ORDER {
                let name = format!("{family}-{letter} ops_per_s");
                let rate = flat
                    .iter()
                    .find(|(n, _)| *n == name)
                    .unwrap_or_else(|| panic!("no {name}"))
                    .1;
                assert!(rate.is_finite() && rate > 0.0, "{name} {rate}");
            }
        }
        plan.passes = Passes::parse("load,mixes").unwrap();
        let first = one_pass(
            "supdb",
            &root.join("first"),
            2_000,
            1,
            &plan,
            &payload,
            None,
        )
        .unwrap();
        assert!(first.flat().iter().any(|(n, _)| n.starts_with("mix100-")));
        assert!(!first.flat().iter().any(|(n, _)| n.starts_with("mix100s-")));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The pass itself refuses a forced arm over a store with no form file to
    /// read, and runs one that has: the same arm at a size under the floor
    /// and over it, and the unforced arm beside it, which reads from none.
    #[test]
    fn the_pass_refuses_a_forced_arm_that_covers_nothing_and_runs_one_that_does() {
        // A pass releases freed memory to the system: not while the test that
        // counts what the release returns is counting.
        let root = std::env::temp_dir().join(format!("supdb-bench-zpass-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(Scale::Quick, vec![], 30_000, 4);
        plan.passes = Passes::parse("load,read").unwrap();
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        let small = one_pass(
            "supdb-nocachezpages",
            &root.join("small"),
            2_000,
            1,
            &plan,
            &payload,
            None,
        );
        let why = small
            .err()
            .expect("the form forced over a store under the floor");
        assert!(
            why.contains("supdb-nocachezpages at 2000") && why.contains("none of"),
            "{why}"
        );
        let count = |p: &OnePass, name: &str| {
            p.counters
                .iter()
                .find(|(n, _)| *n == name)
                .unwrap_or_else(|| panic!("no counter {name}"))
                .1
        };
        let forced = one_pass(
            "supdb-nocachezpages",
            &root.join("forced"),
            30_000,
            1,
            &plan,
            &payload,
            None,
        )
        .unwrap();
        assert_eq!(count(&forced, "zpage_forced"), 2.0, "both stores forced");
        // Every read of the pass, the rate's and the latencies', which made
        // its count and went on to the minimum.
        let made = |workload: &str| {
            let mut of = forced.phase_ops.iter().filter(|p| p.0 == workload);
            let n = of.next().expect("the phase's operations").2;
            assert!(n >= 30_000 && of.next().is_none(), "{workload}: {n}");
            n
        };
        let reads = made("read") + made(READ_LATENCY);
        assert_eq!(count(&forced, "zpage_reads"), reads as f64, "every read");
        assert_eq!(count(&forced, "zpage_rawserves"), 0.0);
        assert!(
            count(&forced, "zpage_form_files_at_end") >= 2.0,
            "one a store"
        );
        let base = one_pass(
            "supdb-nocache",
            &root.join("base"),
            30_000,
            1,
            &plan,
            &payload,
            None,
        )
        .unwrap();
        assert_eq!(count(&base, "zpage_forced"), 0.0);
        assert_eq!(count(&base, "zpage_reads"), 0.0);
        assert_eq!(count(&base, "zpage_form_files_at_end"), 0.0);
        // The counters are in the paired quantities `ab` prints.
        let flat = forced.flat();
        assert!(flat.iter().any(|(n, _)| n == "count zpage_reads"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A rung's divisor is the base times its store's ratio to the bound,
    /// rounded up, and the base for a store the bound holds: ten at three
    /// million keys under a gibibyte, eleven at ten million, eighteen at
    /// ten million under 640 MiB, and a hundred at thirty million under
    /// 332 MiB, whose ratio is 9.996; and a plan that does not
    /// follow the ratio, or has no bound, keeps its own.
    #[test]
    fn a_rungs_divisor_follows_its_stores_ratio_to_the_bound() {
        let ratio =
            |keys: u64, bound: u64| keys as f64 * (KEY_SIZE + VALUE_SIZE) as f64 / bound as f64;
        assert_eq!(rung_div(10, ratio(3_000_000, 1 << 30)), 10);
        assert_eq!(rung_div(10, ratio(10_000_000, 1 << 30)), 11);
        assert_eq!(rung_div(10, ratio(10_000_000, 640 << 20)), 18);
        assert_eq!(rung_div(10, ratio(30_000_000, 332 << 20)), 100);
        assert_eq!(rung_div(10, 0.0), 10);
        assert_eq!(rung_div(1, 2.5), 3);
        let mut p = Plan::new(Scale::Ooc, vec![], 30_000_000, 4);
        p.ratio_div = true;
        // No bound: nothing to take a ratio of.
        assert_eq!(p.store_to_bound(30_000_000), None);
        assert_eq!(p.at_rung(30_000_000).ops_div, OOC_OPS_DIV);
        // Under a bound, each rung's plan takes its store's divisor: a
        // gibibyte holds three million keys' records and not ten million,
        // and a plan that does not follow the ratio keeps its own.
        p.bound = Some(
            serde_json::from_str(
                r#"{"group":"/nonexistent","parent":"/nonexistent","limit":1073741824}"#,
            )
            .unwrap(),
        );
        assert_eq!(p.at_rung(3_000_000).ops_div, 10);
        // The ratio is of the plan's own records, whatever its keys' length.
        let ids = p.store_to_bound(30_000_000).unwrap();
        p.keys = KeyShape::Long;
        let long = p.store_to_bound(30_000_000).unwrap();
        p.keys = KeyShape::Numbered;
        assert!((long / ids - 164.0 / 116.0).abs() < 1e-9, "{long} {ids}");
        assert_eq!(p.at_rung(10_000_000).ops_div, 11);
        assert!(
            !p.at_rung(10_000_000).ratio_div,
            "the rung's own divisor, taken once"
        );
        p.ratio_div = false;
        assert_eq!(p.at_rung(10_000_000).ops_div, OOC_OPS_DIV);
    }

    /// The divisor: at thirty million keys the point reads, the scans, the
    /// mix operations and the lag scans each divide by it, read from the
    /// constant and not written out, so that moving the constant moves
    /// the test with it; at ten thousand keys every divided count sits
    /// on the floor of a thousand, or at the rung where the rung is
    /// smaller; and at the two unbounded scales nothing is divided at
    /// all.
    #[test]
    fn the_divisor_floors_at_a_thousand_and_divides_nothing_at_quick_and_full() {
        let ooc = Plan::new(Scale::Ooc, vec![], 30_000_000, 4);
        assert_eq!(ooc.ops_div, OOC_OPS_DIV);
        let size = 30_000_000u64;
        let scans = size / ooc.scan_len as u64;
        assert_eq!(ooc.divided(size), size / OOC_OPS_DIV);
        assert_eq!(ooc.divided(scans), scans / OOC_OPS_DIV);
        assert_eq!(
            ooc.divided(mix_ops_of(size)),
            mix_ops_of(size) / OOC_OPS_DIV
        );
        // The lag scans are the scan pass's count.
        assert_eq!(ooc.divided(scans.max(1)), scans / OOC_OPS_DIV);
        // The floor at ten thousand keys: the reads at a thousand, the
        // scans at the rung's hundred, the mixes at their own thousand.
        assert_eq!(ooc.divided(10_000), 1_000);
        assert_eq!(ooc.divided(10_000 / ooc.scan_len as u64), 100);
        assert_eq!(ooc.divided(mix_ops_of(10_000)), 1_000);
        assert_eq!(ooc.divided(0), 0);
        for scale in [Scale::Quick, Scale::Full] {
            let p = Plan::new(scale, vec![], 300_000, 4);
            assert_eq!(p.ops_div, 1);
            for n in [1u64, 999, 1_000, 300_000, 30_000_000] {
                assert_eq!(p.divided(n), n, "{scale:?} {n}");
            }
        }
    }

    /// The prime under a bound never exceeds an eighth of it, and without
    /// one is the clamp it always was.
    #[test]
    fn the_prime_under_a_bound_is_at_most_an_eighth_of_it() {
        for size in [10_000u64, 300_000, 3_000_000, 10_000_000] {
            let free = prime_bytes_for(size, None);
            assert!(
                (PRIME_MIN_BYTES..=PRIME_MAX_BYTES).contains(&free),
                "{size}"
            );
            for limit in [MIN_BOUND_BYTES, 1536 << 20, 2048 << 20, 16 << 30] {
                let bounded = prime_bytes_for(size, Some(limit));
                assert!(bounded <= limit / 8, "{size} under {limit}: {bounded}");
                assert!(
                    bounded <= free,
                    "{size} under {limit}: {bounded} over {free}"
                );
                assert_eq!(bounded, free.min(limit / 8));
            }
        }
        assert_eq!(prime_bytes_for(10_000, None), PRIME_MIN_BYTES);
        assert_eq!(prime_bytes_for(10_000_000, None), PRIME_MAX_BYTES);
    }

    /// The pass names parse to the phases they name, an unknown name is
    /// refused naming it, and an empty list is refused too.
    #[test]
    fn the_passes_parse_by_name_and_refuse_a_name_they_lack() {
        // Every name is every pass of a row and the one that is in none
        // unless it is named.
        let all = Passes::parse(&Passes::NAMES.join(",")).unwrap();
        assert_eq!(
            all,
            Passes {
                mixes_threaded: true,
                threads_held: false,
                ..Passes::all()
            }
        );
        assert!(!Passes::all().mixes_threaded && !Passes::paired().mixes_threaded);
        assert!(Passes::parse("mixes-threaded").unwrap().mixes_threaded);
        // So a list of every name is not the row, and a row less some of
        // its passes is said by what it leaves out (`without`): the row's
        // threaded mixes stay the held arms' alone, and nothing it does
        // not name moves.
        let less = Passes::all().without("multi,beside").unwrap();
        assert_eq!(
            less,
            Passes {
                multi: false,
                beside: false,
                ..Passes::all()
            }
        );
        assert!(!less.mixes_threaded && less.threads_held);
        assert!(less.threaded_runs("supdb-heldpartinplace") && !less.threaded_runs("supdb"));
        let on = Passes::all().on();
        assert_eq!(
            less.on(),
            on.iter()
                .copied()
                .filter(|p| !["multi", "beside"].contains(p))
                .collect::<Vec<_>>()
        );
        for name in Passes::NAMES.iter().filter(|n| **n != "mixes-threaded") {
            let less = Passes::all().without(name).unwrap().on();
            assert_eq!(less.len(), on.len() - 1, "{name}");
            assert!(!less.contains(name), "{name}");
        }
        // YCSB's are a row's in core, and a pairing's that names them.
        assert!(!Passes::paired().ycsb && Passes::parse("ycsb").unwrap().ycsb);
        assert!(on.contains(&"threads-held") && !on.contains(&"mixes-threaded"));
        assert!(Passes::all().without("no-such").is_err());
        assert!(Passes::all().without("mixes-threaded").is_err());
        assert!(Passes::all().without("").is_err());
        // Memory is any row's, and no pairing's that does not name it.
        assert!(!Passes::paired().memory && Passes::parse("memory").unwrap().memory);
        let bounded = Passes {
            memory: true,
            ..Passes::paired()
        };
        assert_eq!(Passes::of(Scale::Ooc), bounded);
        assert_eq!(Passes::of(Scale::Quick), Passes::all());
        // A row runs them for the arms of FASTER's guarantee alone, a
        // pairing and a list of passes for none unless they are named, and
        // named they run for every arm.
        assert!(Passes::all().threads_held && !Passes::paired().threads_held);
        for (arm, in_a_row) in [
            ("supdb-heldpartinplace", true),
            ("supdb-heldnoframes", true),
            ("supdb", false),
            ("supdb-ingest", false),
            ("lmdb", false),
            ("rocksdb-tuned-nosync", false),
        ] {
            assert_eq!(Passes::all().threaded_runs(arm), in_a_row, "{arm}, a row");
            assert!(!Passes::paired().threaded_runs(arm), "{arm}, a pairing");
            assert!(
                !Passes::parse("load,mixes").unwrap().threaded_runs(arm),
                "{arm}"
            );
            assert!(
                Passes::parse("mixes-threaded").unwrap().threaded_runs(arm),
                "{arm}"
            );
        }
        let some = Passes::parse("read, scan-threaded,lag").unwrap();
        assert!(some.read && some.scan_threaded && some.lag);
        assert!(!some.load && !some.read_threaded && !some.scan && !some.mixes);
        assert!(!some.scan_mixed);
        // The held-out workload is in no row of the series and no pairing,
        // and no list of passes names it: a release's row alone runs it.
        assert!(!Passes::all().heldout && !Passes::paired().heldout && !all.heldout);
        assert_eq!(
            Passes::release(),
            Passes {
                heldout: true,
                ..Passes::all()
            }
        );
        let why = Passes::parse("read,heldout").unwrap_err();
        assert!(why.contains("read only at a release"), "{why}");
        assert!(Passes::all().multi && Passes::paired().multi);
        let err = Passes::parse("read,scna").unwrap_err();
        assert!(err.contains("scna"), "{err}");
        assert!(Passes::parse("").is_err());
        assert!(Passes::parse(" , ").is_err());
    }

    /// The recovery workloads are a row's in core, and a pairing's or a
    /// bounded row's only where they are named; and a plan a binary from
    /// before them wrote names none.
    #[test]
    fn the_recovery_workloads_run_in_core_rows_and_elsewhere_by_name() {
        assert!(Plan::new(Scale::Quick, vec![], 10_000, 4).passes.recover);
        assert!(Plan::new(Scale::Full, vec![], 10_000, 4).passes.recover);
        assert!(!Plan::new(Scale::Ooc, vec![], 3_000_000, 4).passes.recover);
        assert!(!Passes::paired().recover);
        assert_eq!(
            Passes {
                recover: true,
                threads_held: true,
                memory: true,
                ycsb: true,
                ..Passes::paired()
            },
            Passes::all()
        );
        assert!(Passes::parse("recover").unwrap().recover);
        let mut old = serde_json::to_value(Passes::all()).unwrap();
        old.as_object_mut().unwrap().remove("recover").unwrap();
        old.as_object_mut().unwrap().remove("threads_held").unwrap();
        old.as_object_mut().unwrap().remove("ycsb").unwrap();
        old.as_object_mut().unwrap().remove("memory").unwrap();
        let old: Passes = serde_json::from_value(old).unwrap();
        assert_eq!(old, Passes::paired());
    }

    /// The count names: each of the five under no suffix, a thread
    /// suffix or a lag suffix, and nothing else.
    #[test]
    fn a_count_is_named_under_every_suffix_a_rate_carries() {
        for (base, unit) in COUNTS {
            assert_eq!(count_of(base), Some(base));
            assert_eq!(count_of(&format!("{base}_2t")), Some(base));
            assert_eq!(count_of(&format!("{base}_lag0pct")), Some(base));
            assert_eq!(count_of(&format!("{base}_upd100pct")), Some(base));
            assert_eq!(count_of(&format!("{base}_updpct")), None);
            assert_eq!(count_of(&format!("{base}_lagpct")), None);
            assert_eq!(count_of(&format!("{base}_t")), None);
            assert_eq!(count_of(&format!("{base}2t")), None);
            assert_eq!(count_unit(base), unit);
        }
        assert_eq!(count_of("reads_per_s"), None);
        assert_eq!(count_of("read_bytes"), None);
        assert_eq!(count_unit("not_a_count"), "?");
    }

    /// The thread's stat line is parsed past the comm, which may hold
    /// spaces and parentheses of its own.
    #[test]
    fn the_major_faults_are_the_tenth_field_past_the_comm() {
        let stat = "1234 (a (weird) comm) S 1 2 3 4 5 6 8 0 42 0 0 0";
        assert_eq!(stat_majflt(stat), Some(42));
        assert_eq!(stat_minflt(stat), 8);
        assert_eq!(stat_majflt("garbage"), None);
        // The file is Linux's, and the runner reads it only for a bounded
        // pass, whose bound is a cgroup's.
        #[cfg(target_os = "linux")]
        assert!(majflt_self().is_some_and(|n| n < u64::MAX));
    }

    /// The device's stat line: read I/Os first, read ticks fourth.
    #[test]
    fn the_devices_read_ios_and_ticks_are_its_first_and_fourth_fields() {
        let dir = std::env::temp_dir().join(format!("supdb-bench-devstat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("stat");
        std::fs::write(&p, "  100 2 3000 400   5 6 7 8 0 9 10 0 0 0 0 0 0\n").unwrap();
        assert_eq!(dev_read_stat(&p), Some((100, 400)));
        std::fs::write(&p, "100 2 3000\n").unwrap();
        assert_eq!(dev_read_stat(&p), None);
        assert_eq!(dev_read_stat(&dir.join("none")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The scan floor's file is written once at its length, synced, and
    /// a seek over it reads the same offsets twice: the two floors answer
    /// the same question of the same pages, and a page-aligned read of a
    /// page reads at most the file.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_seek_floor_reads_the_same_offsets_each_time() {
        let root = std::env::temp_dir().join(format!("supdb-bench-seek-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let bytes = 64 * SEEK_READ_BYTES as u64;
        let path = write_scan_floor(&root, bytes).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), bytes);
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        // A second call at the same length rewrites nothing.
        write_scan_floor(&root, bytes).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before
        );
        drop_cache(&path).unwrap();
        let a = seek_floor(&path).unwrap();
        drop_cache(&path).unwrap();
        let b = seek_floor(&path).unwrap();
        for f in [&a, &b] {
            assert!(f.p50_us >= 0.0 && f.p99_us >= f.p50_us);
            assert!(f.amplification >= 0.0);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A pass that runs under no bound is refused where one is named, and a
    /// pairing's table is of the middle of its pairs and of the reps they ran.
    #[test]
    fn a_pass_named_under_a_bound_is_one_that_runs_there() {
        for name in ["read-cold", "mixes-threaded"] {
            let p = || Passes::parse(&format!("load,{name}")).unwrap();
            let why = p().under(true).unwrap_err();
            assert_eq!(why, format!("{name} runs under no bound"));
            assert!(p().under(false).is_ok());
        }
        assert!(Passes::parse("load,lag").unwrap().under(true).is_ok());
        let v = vec![(1.0, 4.0), (2.0, 1.0), (3.0, 9.0), (8.0, 8.0)];
        let q = AbQuantity::of("x".into(), v, vec![1, 2, 4, 5]);
        assert_eq!((q.a, q.b, q.up, q.n), (2.5, 6.0, 2, 3));
        assert_eq!(q.reps, [1, 2, 4, 5]);
    }

    /// A working directory of a run that is over is cleared by the next, and
    /// one whose process lives is left.
    #[test]
    fn a_living_runs_directory_is_left() {
        let tmp = std::env::temp_dir().join(format!("supdb-clears-{}", std::process::id()));
        let mut sleeper = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let of = |rest: &str| tmp.join(format!("supdb-bench-{}{rest}", sleeper.id()));
        let (lives, beside) = (of(""), of("-x"));
        let own = tmp.join(format!("supdb-bench-{}", std::process::id()));
        let (odd, other) = (tmp.join("supdb-bench-old"), tmp.join("supdb-other-1"));
        for d in [&lives, &beside, &own, &odd, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        clear_over(&tmp);
        let there = |of: [&PathBuf; 5]| of.map(|d| d.exists());
        let stood = there([&lives, &beside, &own, &odd, &other]);
        sleeper.kill().unwrap();
        sleeper.wait().unwrap();
        clear_over(&tmp);
        let after = there([&lives, &beside, &own, &odd, &other]);
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(stood, [true, true, false, false, true]);
        assert_eq!(after, [false, false, false, false, true]);
    }
}
