//! The moving workload (`moves`, a workload of `bench long`): one store
//! whose best layout changes under it, for reading the engine's choice of
//! layout (`docs/design.md`, *How a form is chosen*) beside each layout
//! held from the start.
//!
//! Seven phases of the same length on one store:
//!
//! 1. `small-reads`: point reads of a twelfth of the keys, which the memory
//!    limit holds in every layout, or the run is refused (`load`);
//! 2. `grow`: the other eleven twelfths inserted over the phase's length, a
//!    thousand a commit, with point reads between the commits;
//! 3. `reads`: point reads, the store past its limit;
//! 4. `scans`: scans of a hundred entries;
//! 5. `reads-again`: point reads;
//! 6. `shrink`: the oldest eleven twelfths deleted as they were inserted;
//! 7. `small-again`: point reads of the twelfth that is left.
//!
//! Every phase ends by the clock, and the inserts and deletes keep to it, so
//! the arms' stores hold the same keys at the same second and a second of
//! one line is a second of the others. An arm that cannot keep to it
//! finishes its writes late, and its later phases begin where the line says
//! they did. A pass whose engine was asked for other than its phases' names
//! say, or at another time, is refused (`did`), and so is one of a layout
//! that did not answer the reads (`served`). Reads are uniform over the keys
//! there are, and every one hands back a value or the run fails.

use crate::engines::{Batch, Engine};
use crate::line::{Line, Timed};
use crate::long::{self, LongRow, LongRun};
use crate::run::{self, Plan, ZStage};
use crate::workload::{KeyMap, Payload, Rng};
use std::collections::{BTreeMap, BTreeSet};

pub const MOVES: &str = "moves";

/// The default, and each layout held from the start, which moves nothing
/// else (`engines`, `each_forced_layout_is_the_default_but_for_the_layout`):
/// the raw form, the compact form in its two codings, and the stride form.
pub const ARMS: [&str; 5] = [
    "supdb",
    "supdb-nozpages",
    "supdb-zpages",
    "supdb-zpagesrecordraw",
    "supdb-zstrideforced",
];

/// The seconds of a phase: past two of the controller's switches, which
/// come a minute apart at the least.
pub const SECS: f64 = 180.0;

const SCAN: u64 = 100;
const COMMIT: usize = 1_000;
/// The reads between two looks at the clock.
const STEP: u64 = 8;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Does {
    Reads,
    Scans,
    Grows,
    Shrinks,
}

pub(crate) const PHASES: [(&str, Does); 7] = [
    ("small-reads", Does::Reads),
    ("grow", Does::Grows),
    ("reads", Does::Reads),
    ("scans", Does::Scans),
    ("reads-again", Does::Reads),
    ("shrink", Does::Shrinks),
    ("small-again", Does::Reads),
];

/// The parts of the store the first is one of. A limited sitting's limit is
/// a quarter of the whole store's records, and the first store's are a third
/// of that: a layout that keeps a second form beside the raw one takes about
/// twice its records on the disk, and the process has the rest.
const PARTS: u64 = 4 * 3;

/// The keys the store begins and ends with.
fn small(size: u64) -> u64 {
    (size / PARTS).max(SCAN)
}

/// A key of those the workload leaves, for any `k`.
pub fn left(size: u64, k: u64) -> u64 {
    size - small(size) + k % small(size)
}

/// The store the workload begins on, in the layout the arm is named for and
/// within the limit where there is one, or the run is refused.
pub(crate) fn load(
    e: &mut dyn Engine,
    arm: &str,
    size: u64,
    plan: &Plan,
    payload: &Payload,
) -> Result<(), String> {
    long::load(e, small(size), plan, payload)?;
    run::zpages_refusal(arm, small(size), ZStage::Loaded, e.zpages_state())?;
    match (e.size_bytes(), plan.bound_bytes()) {
        (held, Some(limit)) if held > limit => Err(format!(
            "{arm}: the store of {} keys is {held} bytes after its load and the limit is \
             {limit}, so its first phase is not of a store in memory",
            small(size)
        )),
        _ => Ok(()),
    }
}

/// The phases over a store `load` made, each told to `t` as it begins: the
/// operations made.
pub(crate) fn run(
    t: &mut Timed<'_>,
    size: u64,
    km: &KeyMap,
    secs: f64,
    payload: &Payload,
) -> Result<u64, String> {
    let value = payload.value_size() as u64;
    let quota = size - small(size);
    // The keys there are: `from..to`.
    let (mut from, mut to) = (0, small(size));
    let mut at = Rng::new(0x30FE5);
    let mut vrng = Rng::new(0xE4);
    let mut kb = [0u8; 16];
    let mut made = 0;
    let mut batch = Batch::with_capacity(COMMIT, payload.value_size());
    for (name, does) in PHASES {
        let start = t.phase(name);
        let end = start + secs;
        let (mut written, mut bytes, mut want) = (0, 0, 0);
        if matches!(does, Does::Grows | Does::Shrinks) {
            t.paced(quota, secs);
        }
        loop {
            let now = t.elapsed();
            if matches!(does, Does::Grows | Does::Shrinks) {
                let share = ((now - start) / secs).min(1.0);
                let due = (quota as f64 * share) as u64;
                // One commit a turn, so that an arm behind its writes still
                // reads between them.
                if written < due {
                    let n = (quota - written).min(COMMIT as u64);
                    if does == Does::Grows {
                        for k in to..to + n {
                            km.key_into(k, &mut kb);
                            batch.push_key(&kb, payload.get(&mut vrng));
                        }
                        batch.flush(t)?;
                        to += n;
                    } else {
                        let gone: Vec<[u8; 16]> = (from..from + n)
                            .map(|k| {
                                km.key_into(k, &mut kb);
                                kb
                            })
                            .collect();
                        let gone: Vec<&[u8]> = gone.iter().map(|k| &k[..]).collect();
                        t.delete_batch(&gone)?;
                        from += n;
                    }
                    written += n;
                    made += n;
                }
                if now >= end && written == quota {
                    break;
                }
            } else if now >= end {
                break;
            }
            for _ in 0..STEP {
                if does == Does::Scans {
                    km.key_into(from + at.below(to - from - SCAN + 1), &mut kb);
                    bytes += t.range(&kb, SCAN as usize)? as u64;
                    want += SCAN * value;
                } else {
                    km.key_into(from + at.below(to - from), &mut kb);
                    bytes += t.get(&kb)? as u64;
                    want += value;
                }
                made += 1;
            }
        }
        if bytes != want {
            return Err(format!(
                "{name}: handed back {bytes} bytes where the store holds {want}; a wrong answer \
                 is not a measurement"
            ));
        }
    }
    Ok(made)
}

/// Refuses a pass whose phases were not what they are named: each asks the
/// engine for the kinds of operation its name says and no other, writes the
/// whole of its eleven twelfths where it writes and no record before a commit
/// ahead of its time, and lasts its seconds. Read from what the engine was
/// handed (`line::Asked`), and from the clock as each commit was.
pub(crate) fn did(l: &Line, size: u64, secs: f64) -> Result<(), String> {
    let spans = l.spans();
    let names = spans.iter().map(|s| s.name);
    if !names.clone().eq(PHASES.iter().map(|p| p.0)) {
        return Err(format!("its phases are {:?}", names.collect::<Vec<_>>()));
    }
    let quota = size - small(size);
    for (s, (name, does)) in spans.iter().zip(PHASES) {
        let a = s.asked;
        let (reads, scans) = (a.gets > 0, a.scans > 0);
        let (puts, deletes) = (a.puts, a.deletes);
        let as_named = match does {
            Does::Reads => (reads, scans, puts, deletes) == (true, false, 0, 0),
            Does::Scans => (reads, scans, puts, deletes) == (false, true, 0, 0),
            Does::Grows => (reads, scans, puts, deletes) == (true, false, quota, 0),
            Does::Shrinks => (reads, scans, puts, deletes) == (true, false, 0, quota),
        };
        if !as_named {
            return Err(format!("{name} asked for {a:?}"));
        }
        match (matches!(does, Does::Grows | Does::Shrinks), s.ahead) {
            (false, None) => {}
            (true, Some(n)) if n <= COMMIT as u64 => {}
            (true, Some(n)) => {
                return Err(format!(
                    "{name} wrote {n} records before their time, where a commit is {COMMIT}"
                ))
            }
            (_, ahead) => return Err(format!("{name} was held to a pace of {ahead:?}")),
        }
        if s.secs() < secs {
            return Err(format!("{name} lasted {:.3} s of {secs}", s.secs()));
        }
    }
    Ok(())
}

/// Refuses a pass under a limit whose phases were not in the state they are
/// named for, by its group's own counts: `small-reads` is of a store in
/// memory, so it reads back no more than the store's files once, which a store
/// past its memory does many times over; and `reads`, `scans` and
/// `reads-again` are of one past its limit, so each reads some of it back. The
/// other three are held to nothing: `grow` and `shrink` go from the one state
/// to the other, and the merges of the deletes go on into `small-again`. What
/// each read back is in the row's table.
pub(crate) fn in_state(l: &Line) -> Result<(), String> {
    let back = l
        .refaulted_bytes()
        .ok_or("its group's memory was not read at each phase")?;
    // The greater of the files as the first phase began and ended: a form
    // file is written in it.
    let files = l.phases.iter().take(2).map(|p| p.files).max().unwrap_or(0);
    for ((name, _), back) in PHASES.iter().zip(back) {
        if *name == PHASES[0].0 && back > files {
            return Err(format!(
                "{name} read {back} bytes back into a memory the first store, {files} bytes of \
                 files, was to fit in"
            ));
        }
        if ["reads", "scans", "reads-again"].contains(name) && back == 0 {
            return Err(format!(
                "{name} read nothing back, so its store is not past the limit"
            ));
        }
    }
    Ok(())
}

/// What a layout held from the start answers from.
#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Raw,
    Compact,
    Stride,
}

/// The layout each arm of `ARMS` holds, the default having none to hold.
fn layout(arm: &str) -> Option<Layout> {
    Some(match arm {
        "supdb-nozpages" => Layout::Raw,
        "supdb-zpages" | "supdb-zpagesrecordraw" => Layout::Compact,
        "supdb-zstrideforced" => Layout::Stride,
        _ => return None,
    })
}

/// Refuses a pass of a held layout that another answered for, by the
/// engine's own counts. In each phase that only reads, a second form held is
/// to have answered more than the raw form was read for want of a form file
/// and files of the other form answered together. The raw form held is to
/// have had no answer from a form file in any phase.
pub(crate) fn served(l: &Line, arm: &str) -> Result<(), String> {
    let Some(held) = layout(arm) else {
        return Ok(());
    };
    let moved = |name: &str| {
        l.moved(name)
            .ok_or_else(|| format!("its engine keeps no count of {name}"))
    };
    let (reads, stride) = (moved("form_reads")?, moved("stride_reads")?);
    let (scans, raw_scans) = (moved("form_scans")?, moved("formless_scans")?);
    let raw = moved("formless_reads")?;
    for (i, (name, does)) in PHASES.into_iter().enumerate() {
        let compact = reads[i].saturating_sub(stride[i]);
        let (form, own, other) = match (held, does) {
            (Layout::Raw, _) => match reads[i] + scans[i] {
                0 => continue,
                n => {
                    return Err(format!(
                        "{name}: {n} answers came from a form file, and the raw form is held"
                    ))
                }
            },
            (_, Does::Grows | Does::Shrinks) => continue,
            // A scan's count is of a second form, whichever it is.
            (_, Does::Scans) => ("second", scans[i], raw_scans[i]),
            (Layout::Compact, Does::Reads) => ("compact", compact, stride[i] + raw[i]),
            (Layout::Stride, Does::Reads) => ("stride", stride[i], compact + raw[i]),
        };
        if own <= other {
            return Err(format!(
                "{name}: the {form} form is held and answered {own} where another answered \
                 {other}, so this is not a measurement of it"
            ));
        }
    }
    Ok(())
}

/// The operations a second of each phase of a run, its own over its own
/// time: a late arm's phases begin inside a second.
pub fn rates(r: &LongRun) -> Vec<(String, f64)> {
    let spans = r.line.spans();
    spans
        .iter()
        .map(|s| (s.name.to_string(), s.rate()))
        .collect()
}

/// The seconds a run went on past its phases' lengths, `secs` each: what it
/// was behind in its writes.
pub fn late(r: &LongRun, secs: f64) -> f64 {
    r.line.secs - secs * r.line.phases.len() as f64
}

/// How a held layout stands to the default over the whole workload: the
/// geometric mean over the phases of the time it takes to do what the default
/// did there, over the default's own time, so that a layout twice as fast in
/// one phase and half as fast in another is level, whichever of the two is
/// the base. Above one the default ends ahead of it, below one behind. A
/// phase counts once and not by its operations, of which the phases in
/// memory make a hundred times as many. The phases that write
/// are of the same writes in every arm, and are counted by their reads and
/// writes together. A run of each arm is paired with the default's of the
/// same number.
pub fn against_default(row: &LongRow) -> BTreeMap<(String, u32), f64> {
    let runs = || row.runs.iter().filter(|r| r.workload == MOVES && !r.killed);
    let mut out = BTreeMap::new();
    for held in runs().filter(|r| r.arm != ARMS[0]) {
        let Some(base) = runs().find(|r| r.arm == ARMS[0] && r.run == held.run) else {
            continue;
        };
        let (b, h) = (rates(base), rates(held));
        if b.len() != h.len() || b.is_empty() {
            continue;
        }
        let logs = b.iter().zip(&h).map(|(b, h)| (b.1 / h.1).ln());
        out.insert(
            (held.arm.clone(), held.run),
            (logs.sum::<f64>() / b.len() as f64).exp(),
        );
    }
    out
}

/// How the default stood to the layouts held, over the runs of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Standing {
    /// The runs of the default, and those of them a limit killed.
    pub runs: usize,
    pub killed: usize,
    /// The runs every held layout of the row has one of the same number of,
    /// killed or not, which are all that is said of `ahead` and `best`; and
    /// those of them the default was ahead of every layout in.
    pub whole: usize,
    pub ahead: usize,
    /// The held layout nearest it, or furthest ahead: the least median of its
    /// runs' times over the default's, a killed run's time without end. None
    /// where the default finished no run beside them all.
    pub best: Option<Best>,
}

/// A held layout's times over the default's: the median of its runs, the
/// least and the most of those that finished, and the runs that were killed.
#[derive(Clone, Debug, PartialEq)]
pub struct Best {
    pub arm: String,
    pub median: f64,
    pub least: f64,
    pub most: f64,
    pub killed: usize,
}

/// `Standing` over the row, or none where the default has no run.
pub fn standing(row: &LongRow) -> Option<Standing> {
    let runs = || row.runs.iter().filter(|r| r.workload == MOVES);
    let defaults: Vec<&LongRun> = runs().filter(|r| r.arm == ARMS[0]).collect();
    if defaults.is_empty() {
        return None;
    }
    let finished = against_default(row);
    let mut times: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    let layouts: BTreeSet<&str> = runs()
        .map(|r| r.arm.as_str())
        .filter(|a| *a != ARMS[0])
        .collect();
    let (mut whole, mut ahead) = (0, 0);
    for d in &defaults {
        let beside = |arm: &&str| runs().any(|r| r.arm == **arm && r.run == d.run);
        if layouts.is_empty() || !layouts.iter().all(beside) {
            continue;
        }
        whole += 1;
        if d.killed {
            continue;
        }
        let mut all = true;
        for arm in &layouts {
            // A killed run has no time.
            let time = finished.get(&(arm.to_string(), d.run));
            let time = time.copied().unwrap_or(f64::INFINITY);
            all &= time > 1.0;
            times.entry(arm).or_default().push(time);
        }
        ahead += usize::from(all);
    }
    let of = |(arm, mut t): (&str, Vec<f64>)| {
        t.sort_by(f64::total_cmp);
        let alive = t.iter().filter(|t| t.is_finite()).count();
        Best {
            arm: arm.into(),
            median: (t[(t.len() - 1) / 2] + t[t.len() / 2]) / 2.0,
            least: t[0],
            most: t[alive.max(1) - 1],
            killed: t.len() - alive,
        }
    };
    let best = times.into_iter().map(of);
    Some(Standing {
        runs: defaults.len(),
        killed: defaults.iter().filter(|d| d.killed).count(),
        whole,
        ahead,
        best: best.min_by(|a, b| a.median.total_cmp(&b.median)),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::line::{Asked, Phase, Taken};
    use crate::long::tests::{phased, row_of, run_of};

    fn moving(arm: &str, run: u32, ops: &[u64], at: &[f64]) -> LongRun {
        let names = ["a", "b", "c"];
        let phases: Vec<(&str, f64)> = names.into_iter().zip(at.iter().copied()).collect();
        phased(run_of(arm, MOVES, run, ops), &phases)
    }

    /// Reads at forty thousand a second until past the third second and a
    /// half, and scans at five hundred: the scans' rate is of the scans.
    #[test]
    fn a_phase_is_its_own_operations_wherever_it_begins() {
        let r = moving("supdb", 1, &[10, 20, 30, 5, 7], &[0.0, 2.0, 3.0]);
        let got: Vec<f64> = rates(&r).into_iter().map(|p| p.1).collect();
        assert_eq!(got, [15.0, 30.0, 6.0]);
        assert_eq!(late(&r, 1.5), 0.5);
        let mut r = moving("supdb", 1, &[1; 7], &[0.0, 3.6]);
        r.line.secs = 7.0;
        r.line.phases[1].before.puts = 144_000;
        r.line.asked.puts = 144_000 + 1_700;
        let got: Vec<f64> = rates(&r).into_iter().map(|p| p.1.round()).collect();
        assert_eq!(got, [40_000.0, 500.0]);
    }

    /// A layout twice as fast in one phase and half as fast in the other
    /// is level with the default over the two, as its mirror is, however many
    /// operations each phase makes; and a run is held to the default's run
    /// of its number.
    #[test]
    fn a_layout_is_read_by_the_time_the_defaults_work_takes_it() {
        let two = [0.0, 1.0];
        let row = row_of(vec![
            moving("supdb", 1, &[1_000, 10], &two),
            moving("supdb-nozpages", 1, &[2_000, 5], &two),
            moving("supdb-zpages", 1, &[500, 20], &two),
            moving("supdb-nozpages", 2, &[1, 1], &two),
            moving("supdb-zstrideforced", 1, &[4_000, 10], &two),
        ]);
        let got = against_default(&row);
        assert_eq!(got.len(), 3, "the second run has no default beside it");
        let of = |arm: &str| (got[&(arm.to_string(), 1)] * 1e9).round() / 1e9;
        assert_eq!((of("supdb-nozpages"), of("supdb-zpages")), (1.0, 1.0));
        // Four times as fast in one phase and level in the other.
        assert_eq!(of("supdb-zstrideforced"), 0.5);
    }

    fn dead(arm: &str, run: u32) -> LongRun {
        let mut r = run_of(arm, MOVES, run, &[]);
        r.killed = true;
        r
    }

    /// The runs are counted and never averaged: one slow run of a layout does
    /// not put the default ahead of it, nor does the one run of a layout that
    /// lived stand for those that were killed.
    #[test]
    fn the_default_is_ahead_in_so_many_runs() {
        let of = |arm: &str, run, rate: u64| moving(arm, run, &[rate], &[0.0]);
        let mut runs = Vec::new();
        for run in 1..=3 {
            runs.push(of("supdb", run, 900));
            runs.push(of(
                "supdb-zpages",
                run,
                [1_800, 200, 1_800][run as usize - 1],
            ));
        }
        let mut row = row_of(runs);
        let best = |arm: &str, median, least, most, killed| {
            Some(Best {
                arm: arm.into(),
                median,
                least,
                most,
                killed,
            })
        };
        let of_row = |row: &LongRow| {
            let s = standing(row).unwrap();
            // To nine places: the mean is by logarithms.
            let to = |x: f64| (x * 1e9).round() / 1e9;
            let best = s.best.map(|b| Best {
                median: to(b.median),
                least: to(b.least),
                most: to(b.most),
                ..b
            });
            ((s.whole, s.killed, s.ahead), best)
        };
        let zpages = || best("supdb-zpages", 0.5, 0.5, 4.5, 0);
        assert_eq!(of_row(&row), ((3, 0, 1), zpages()));
        // Faster than any, and killed in two runs of three.
        row.runs.extend([
            dead("supdb-nozpages", 1),
            of("supdb-nozpages", 2, 9_000),
            dead("supdb-nozpages", 3),
        ]);
        assert_eq!(of_row(&row), ((3, 0, 0), zpages()));
        row.runs.retain(|r| r.arm != "supdb-zpages");
        let raw = best("supdb-nozpages", f64::INFINITY, 0.1, 0.1, 2);
        assert_eq!(of_row(&row), ((3, 0, 2), raw));
        // The default killed is ahead of nothing.
        for r in row.runs.iter_mut().filter(|r| r.arm == "supdb") {
            r.killed = true;
        }
        assert_eq!(of_row(&row), ((3, 3, 0), None));
        row.runs.retain(|r| r.arm != "supdb");
        assert_eq!(standing(&row), None);
        // Three runs of the default and one of each layout is one run that
        // says how they stand.
        let mut row = row_of((1..=3).map(|run| of("supdb", run, 900)).collect());
        assert_eq!(of_row(&row), ((0, 0, 0), None));
        row.runs.push(of("supdb-zpages", 1, 300));
        row.runs.push(of("supdb-nozpages", 1, 100));
        let one = best("supdb-zpages", 3.0, 3.0, 3.0, 0);
        assert_eq!(of_row(&row), ((1, 0, 1), one.clone()));
        row.runs.push(of("supdb-zpages", 2, 9_000));
        assert_eq!(of_row(&row), ((1, 0, 1), one), "the raw form has no second");
    }

    /// The line of a pass of two seconds a phase over a thousand keys, of
    /// which 900 come and go, whose engine counts what `form` says of each
    /// phase: the reads of a form file, those of them of a stride file, the
    /// scans of either, and the reads and the scans there was no file for.
    pub fn good(form: impl Fn(&str) -> [u64; 5]) -> Line {
        let names = [
            "form_reads",
            "stride_reads",
            "form_scans",
            "formless_reads",
            "formless_scans",
        ];
        let mut counts: BTreeMap<String, u64> = names.map(|n| (n.to_string(), 7)).into();
        let mut l = Line::default();
        for (i, (name, does)) in PHASES.into_iter().enumerate() {
            l.phases.push(Phase {
                name: name.into(),
                at: 2.0 * i as f64,
                before: l.asked,
                ahead: matches!(does, Does::Grows | Does::Shrinks).then_some(990),
                memory: None,
                files: [40, 50, 900][i.min(2)] * crate::bound::page_size(),
                counts: counts.clone(),
            });
            let a = &mut l.asked;
            match does {
                Does::Scans => a.scans += 9,
                _ => a.gets += 9,
            }
            match does {
                Does::Grows => a.puts += 900,
                Does::Shrinks => a.deletes += 900,
                _ => {}
            }
            for (name, n) in names.into_iter().zip(form(name)) {
                *counts.get_mut(name).unwrap() += n;
            }
        }
        l.counts = counts;
        l.ops = vec![1; 14];
        l.secs = 14.0;
        l
    }

    /// A limited pass is of a first store in memory and a grown one past it.
    #[test]
    fn a_limited_pass_out_of_its_state_is_refused() {
        let of = |back: [u64; 7]| {
            let mut l = good(|_| [0; 5]);
            let mut held = Taken::default();
            for (p, back) in l.phases.iter_mut().zip(back) {
                p.memory = Some(held);
                held.refaults += back;
            }
            l.memory = Some(held);
            in_state(&l)
        };
        // The first phase's store ends it at fifty pages of files.
        assert_eq!(of([50, 0, 9, 9, 9, 0, 0]), Ok(()));
        let why = of([51, 0, 9, 9, 9, 0, 0]).unwrap_err();
        assert!(why.starts_with("small-reads read "), "{why}");
        for past in [2, 3, 4] {
            let mut back = [9; 7];
            back[past] = 0;
            let why = of(back).unwrap_err();
            let said = format!("{} read nothing back", PHASES[past].0);
            assert!(why.starts_with(&said), "{why}");
        }
        let why = in_state(&good(|_| [0; 5])).unwrap_err();
        assert!(why.contains("was not read"), "{why}");
    }

    /// A held layout answers more of each phase that reads than any other
    /// does, or the pass is refused by the phase and the form: where it
    /// answered nothing, where the other form's files did or the raw form
    /// did, and where the raw form held was not what was read. The phases
    /// that write are not asked, and the default holds nothing.
    #[test]
    fn a_held_layout_that_did_not_answer_is_refused() {
        let by = |arm: &str, form: &dyn Fn(&str) -> [u64; 5]| served(&good(form), arm);
        let (compact, stride) = ([9, 0, 9, 0, 0], [9, 9, 9, 0, 0]);
        let (none, raw) = ([0; 5], [0, 0, 0, 9, 9]);
        let writes = |n: &str| ["grow", "shrink"].contains(&n);
        for (arm, own, most, half) in [
            ("supdb-zpages", compact, [5, 0, 5, 4, 4], [8, 4, 4, 0, 4]),
            (
                "supdb-zpagesrecordraw",
                compact,
                [9, 4, 5, 0, 4],
                [4, 0, 4, 4, 4],
            ),
            (
                "supdb-zstrideforced",
                stride,
                [7, 5, 5, 2, 4],
                [6, 4, 4, 2, 4],
            ),
        ] {
            assert_eq!(by(arm, &|_| own), Ok(()), "{arm}");
            let quiet = |n: &str| if writes(n) { raw } else { own };
            assert_eq!(by(arm, &quiet), Ok(()), "{arm}");
            for (phase, _) in PHASES.iter().filter(|p| !writes(p.0)) {
                let but = |by| move |n: &str| if n == *phase { by } else { own };
                for other in [none, raw, half] {
                    let why = by(arm, &but(other)).expect_err(phase);
                    let said = format!("{phase}: the ");
                    assert!(why.starts_with(&said) && why.contains("held"), "{why}");
                }
                assert_eq!(by(arm, &but(most)), Ok(()), "{arm} {phase}");
            }
        }
        // Each form's reads are not the other's.
        by("supdb-zpages", &|_| stride).unwrap_err();
        by("supdb-zstrideforced", &|_| compact).unwrap_err();
        assert_eq!(by("supdb-nozpages", &|_| raw), Ok(()));
        for one in [[1, 0, 0, 0, 0], [0, 0, 1, 0, 0]] {
            let why = by("supdb-nozpages", &|n| if n == "grow" { one } else { none });
            assert!(why.unwrap_err().contains("the raw form is held"));
        }
        assert_eq!(by("supdb", &|_| none), Ok(()));
        // An engine that keeps no such count cannot say.
        let mut mute = good(|_| compact);
        mute.phases[3].counts.clear();
        let why = served(&mute, "supdb-zpages").unwrap_err();
        assert!(why.contains("no count of form_reads"), "{why}");
        // Every held arm of the workload has a layout to be held to.
        assert!(ARMS[1..].iter().all(|a| layout(a).is_some()) && layout(ARMS[0]).is_none());
    }

    /// The first store of every layout, as its files are on the disk, is
    /// under a quarter of the whole store's records, which is the limit of a
    /// limited sitting; and one that is not under its limit is refused.
    #[test]
    fn the_first_store_is_within_the_limit_in_every_layout() {
        const SIZE: u64 = 400_000;
        let root = std::env::temp_dir().join(format!("supdb-moves-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut plan = Plan::new(crate::Scale::Full, Vec::new(), SIZE, 1);
        let payload = Payload::new(plan.value_size, plan.compress, 0xE1);
        let quarter = SIZE * (16 + plan.value_size as u64) / 4;
        let held = |arm: &str, n: u32, plan: &Plan| {
            let dir = root.join(format!("{arm}-{n}"));
            std::fs::create_dir_all(&dir).unwrap();
            let mut e = crate::engines::open(arm, &dir, 1).unwrap();
            load(&mut *e, arm, SIZE, plan, &payload).map(|()| e.size_bytes())
        };
        for arm in ARMS {
            let bytes = held(arm, 0, &plan).unwrap();
            assert!(bytes < quarter, "{arm}: {bytes} bytes of {quarter}");
        }
        // Under the first store's records alone, which no layout is.
        let under = small(SIZE) * plan.value_size as u64 / 4;
        let bound = serde_json::json!({ "group": root, "parent": root, "limit": under });
        plan.bound = Some(serde_json::from_value(bound).unwrap());
        let why = held(ARMS[1], 1, &plan).expect_err("a store over its limit");
        assert!(why.contains(&format!("the limit is {under}")), "{why}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Each phase is held to the kinds its name says, to its eleven twelfths,
    /// to their times and to its length.
    #[test]
    fn a_phase_that_did_another_thing_is_refused() {
        let fine = || good(|_| [0; 5]);
        let held = |l: &Line| did(l, 1_000, 2.0);
        assert_eq!(held(&fine()), Ok(()));
        let refused = |change: &dyn Fn(&mut Line), said: &str| {
            let mut l = fine();
            change(&mut l);
            let why = held(&l).expect_err(said);
            assert!(why.contains(said), "{why}");
        };
        // The kinds, a phase at a time: what it asked moved from its own to
        // another, seen from the next phase's start.
        let asks = |i: usize, change: &'static dyn Fn(&mut Asked)| {
            move |l: &mut Line| {
                for p in &mut l.phases[i + 1..] {
                    change(&mut p.before);
                }
                change(&mut l.asked);
            }
        };
        refused(
            &asks(3, &|a| (a.scans, a.gets) = (a.scans - 9, a.gets + 9)),
            "scans asked for",
        );
        refused(&asks(2, &|a| a.scans += 1), "reads asked for");
        refused(&asks(4, &|a| a.puts += 1), "reads-again asked for");
        refused(&asks(1, &|a| a.puts -= 1), "grow asked for");
        refused(&asks(5, &|a| a.deletes += 1), "shrink asked for");
        refused(&asks(1, &|a| a.gets -= 9), "grow asked for");
        let ahead = |by| move |l: &mut Line| l.phases[1].ahead = Some(by);
        refused(&ahead(1_001), "grow wrote 1001 records before their time");
        let mut level = fine();
        ahead(1_000)(&mut level);
        assert_eq!(held(&level), Ok(()));
        refused(
            &|l| l.phases[5].ahead = None,
            "shrink was held to a pace of None",
        );
        refused(&|l| l.phases[4].at = 7.99, "scans lasted 1.990 s of 2");
        refused(&|l| l.secs = 13.9, "small-again lasted 1.900 s of 2");
        refused(&|l| l.phases[0].name = "reads".into(), "its phases are");
    }

    #[test]
    fn what_is_left_is_the_newest_twelfth() {
        assert_eq!((left(12_000, 0), left(12_000, 999)), (11_000, 11_999));
        assert_eq!(left(12_000, 1_000), 11_000);
        // Never fewer than a scan's entries.
        assert_eq!(left(1_000, 100), 900);
    }
}
