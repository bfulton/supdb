//! What a row says it is without, for the tests that count a row's samples.
//!
//! Some cells are left out of a rep by what the machine did: a rate the arm
//! did not hold, what a snapshot kept where the pass could not say, a cold
//! read whose premise failed. The row names each (`Row::left_out`,
//! `Row::cold_refused`), and a sample missing with no word is a sample lost.

use std::collections::{BTreeMap, BTreeSet};

use supdb_bench::run::{offered_rate, COLD_WORKLOAD, SNAPSHOT_HOLD};

/// What a row holds of updates offered at a rate, and of an arm that did not
/// hold the rate too.
const AT_ANY_RATE: [&str; 4] = ["ops", "rewrites", "secs", "updates_per_s"];
/// And what it holds of an arm that held it alone.
const AT_A_RATE_HELD: [&str; 9] = [
    "commit_p999_us",
    "commit_p99_us",
    "commits",
    "device_bytes_per_byte",
    "p50_us",
    "p999_us",
    "p99_us",
    "reads",
    "reads_per_s",
];

/// The reps `row` says it is without of a cell. The row is of one rung.
fn said(row: &serde_json::Value, workload: &str, arm: &str, quantity: &str) -> usize {
    // A row that is without nothing has no such list.
    let list = |name: &str| row[name].as_array().map_or(&[][..], Vec::as_slice);
    if workload == COLD_WORKLOAD {
        let refused = list("cold_refused").iter().filter(|r| r["arm"] == arm);
        return if quantity == "reads_per_s" {
            refused.count()
        } else {
            0
        };
    }
    let cell = if workload == SNAPSHOT_HOLD {
        format!("{SNAPSHOT_HOLD} {quantity} at ")
    } else if offered_rate(workload).is_some() && !AT_ANY_RATE.contains(&quantity) {
        assert!(
            AT_A_RATE_HELD.contains(&quantity),
            "{workload} {quantity}: held at any rate, or at a rate held alone?"
        );
        format!("{workload} reads, tails and bytes read at ")
    } else {
        return 0;
    };
    let named = list("left_out").iter();
    named
        .filter(|l| l[0] == arm && l[1].as_str().unwrap().starts_with(&cell))
        .count()
}

/// Counts into `mine`, the samples a cell of `row`, the reps the row says it
/// is without, for every cell of `mine` or of `other`. `of` is a key's
/// workload, arm and quantity.
pub fn count_said<K: Ord + Clone>(
    mine: &mut BTreeMap<K, usize>,
    row: &serde_json::Value,
    other: &BTreeMap<K, usize>,
    of: impl Fn(&K) -> (&str, &str, &str),
) {
    let cells: BTreeSet<K> = mine.keys().chain(other.keys()).cloned().collect();
    for cell in cells {
        let (workload, arm, quantity) = of(&cell);
        let n = said(row, workload, arm, quantity);
        if n > 0 {
            *mine.entry(cell).or_default() += n;
        }
    }
}
