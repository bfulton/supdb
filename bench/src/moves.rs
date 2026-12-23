//! The moving workload (`moves`, a workload of `bench long`): one store
//! whose best layout changes under it, for reading the engine's choice of
//! layout (`docs/design.md`, *How a form is chosen*) beside each layout
//! held from the start.
//!
//! Seven phases of the same length on one store:
//!
//! 1. `small-reads`: point reads of a fifth of the keys, which the memory
//!    limit is to hold;
//! 2. `grow`: the other four fifths inserted over the phase's length, a
//!    thousand a commit, with point reads between the commits;
//! 3. `reads`: point reads, the store past its limit;
//! 4. `scans`: scans of a hundred entries;
//! 5. `reads-again`: point reads;
//! 6. `shrink`: the oldest four fifths deleted as they were inserted;
//! 7. `small-again`: point reads of the fifth that is left.
//!
//! Every phase ends by the clock, and the inserts and deletes keep to it, so
//! the arms' stores hold the same keys at the same second and a second of
//! one line is a second of the others. An arm that cannot keep to it
//! finishes its writes late, and its later phases begin where the line says
//! they did. Reads are uniform over the keys there are, and every one hands
//! back a value or the run fails.

use crate::engines::{Batch, Engine};
use crate::line::Timed;
use crate::long::{self, LongRow, LongRun};
use crate::run::Plan;
use crate::workload::{KeyMap, Payload, Rng};
use std::collections::BTreeMap;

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

/// The keys the store begins and ends with.
fn small(size: u64) -> u64 {
    (size / 5).max(SCAN)
}

/// A key of those the workload leaves, for any `k`.
pub fn left(size: u64, k: u64) -> u64 {
    size - small(size) + k % small(size)
}

/// The store the workload begins on.
pub(crate) fn load(
    e: &mut dyn Engine,
    size: u64,
    plan: &Plan,
    payload: &Payload,
) -> Result<(), String> {
    long::load(e, small(size), plan, payload)
}

/// The phases over a store `load` made: the operations made, and the second
/// each phase began in.
pub(crate) fn run(
    t: &mut Timed<'_>,
    size: u64,
    km: &KeyMap,
    secs: f64,
    payload: &Payload,
) -> Result<(u64, Vec<(String, u64)>), String> {
    let value = payload.value_size() as u64;
    let quota = size - small(size);
    // The keys there are: `from..to`.
    let (mut from, mut to) = (0, small(size));
    let mut at = Rng::new(0x30FE5);
    let mut vrng = Rng::new(0xE4);
    let mut kb = [0u8; 16];
    let mut made = 0;
    let mut phases = Vec::new();
    let mut end = 0.0f64;
    let mut batch = Batch::with_capacity(COMMIT, payload.value_size());
    for (name, does) in PHASES {
        let start = end.max(t.elapsed());
        end = start + secs;
        phases.push((name.to_string(), start as u64));
        let (mut written, mut bytes, mut want) = (0, 0, 0);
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
    Ok((made, phases))
}

/// The operations a second of each phase of a run.
pub fn rates(r: &LongRun) -> Vec<(String, f64)> {
    let ends = (r.phases.iter().skip(1).map(|p| p.1)).chain([r.line.ops.len() as u64]);
    let of = |(name, from): &(String, u64), to: u64| {
        let ops = r.line.ops.get(*from as usize..to as usize).unwrap_or(&[]);
        let rate = ops.iter().sum::<u64>() as f64 / ops.len().max(1) as f64;
        (name.clone(), rate)
    };
    r.phases.iter().zip(ends).map(|(p, to)| of(p, to)).collect()
}

/// How a held layout stands to the default over the whole workload: the time
/// it takes to do in each phase what the default did there, over the
/// default's own time. Above one the default ends ahead of it, below one
/// behind. A phase counts by its length and not by its operations, of which
/// the phases in memory make a hundred times as many. The phases that write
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
        let times = b.iter().zip(&h).map(|(b, h)| b.1 / h.1);
        out.insert(
            (held.arm.clone(), held.run),
            times.sum::<f64>() / b.len() as f64,
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::long::tests::{row_of, run_of};

    fn moving(arm: &str, run: u32, ops: &[u64], at: &[u64]) -> LongRun {
        let mut r = run_of(arm, MOVES, run, ops);
        r.phases = at.iter().map(|a| (format!("p{a}"), *a)).collect();
        r
    }

    #[test]
    fn a_phase_is_its_own_seconds() {
        let r = moving("supdb", 1, &[10, 20, 30, 5, 7], &[0, 2, 3]);
        let got: Vec<f64> = rates(&r).into_iter().map(|p| p.1).collect();
        assert_eq!(got, [15.0, 30.0, 6.0]);
    }

    /// A layout twice as fast in one phase and half as fast in the other
    /// takes a quarter longer over the two, however many operations each
    /// phase makes; and a run is held to the default's run of its number.
    #[test]
    fn a_layout_is_read_by_the_time_the_defaults_work_takes_it() {
        let row = row_of(vec![
            moving("supdb", 1, &[1_000, 10], &[0, 1]),
            moving("supdb-nozpages", 1, &[2_000, 5], &[0, 1]),
            moving("supdb-zpages", 1, &[500, 20], &[0, 1]),
            moving("supdb-nozpages", 2, &[1, 1], &[0, 1]),
            moving("supdb-zstrideforced", 1, &[4_000, 10], &[0, 1]),
        ]);
        let got = against_default(&row);
        assert_eq!(got.len(), 3, "the second run has no default beside it");
        assert_eq!(got[&("supdb-nozpages".to_string(), 1)], 1.25);
        assert_eq!(got[&("supdb-zpages".to_string(), 1)], 1.25);
        // Four times as fast in one phase and level in the other.
        assert_eq!(got[&("supdb-zstrideforced".to_string(), 1)], 0.625);
    }

    #[test]
    fn what_is_left_is_the_newest_fifth() {
        assert_eq!((left(1_000, 0), left(1_000, 199)), (800, 999));
        assert_eq!(left(1_000, 200), 800);
    }
}
