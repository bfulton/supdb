//! The bounds of the numbers in `Options`: the one place that says how
//! small and how large each may be, asked where the options are checked
//! (`check_options`), so that a number that sizes an allocation, a mapping
//! or a thread's work is refused by its name before the store touches its
//! directory, and never met as an allocator's abort or an overflow
//! somewhere inside.
//!
//! Every number has a row, those any value of which is sound among them,
//! whose row says so by its bounds. `every_number_has_its_bounds` reads the
//! fields from the structs' own source and holds the rows to them, so an
//! option added without its bounds fails there.

use super::*;

/// A number of the options, held where it lies.
enum Number<'a> {
    Usize(&'a mut usize),
    U64(&'a mut u64),
    U32(&'a mut u32),
    U8(&'a mut u8),
    /// One that may be left out, which no bound refuses.
    SomeUsize(&'a mut Option<usize>),
    SomeU64(&'a mut Option<u64>),
}

impl Number<'_> {
    fn get(&self) -> Option<u64> {
        match self {
            Number::Usize(n) => Some(**n as u64),
            Number::U64(n) => Some(**n),
            Number::U32(n) => Some(**n as u64),
            Number::U8(n) => Some(**n as u64),
            Number::SomeUsize(n) => n.map(|n| n as u64),
            Number::SomeU64(n) => **n,
        }
    }
}

/// An option's bounds, both allowed.
struct Bounds {
    /// The option as its caller spells it from an `Options`.
    name: &'static str,
    least: u64,
    /// `ANY` for no most: the number is a count or a size compared with
    /// what stands, sums and products of it saturating, and sizes nothing.
    most: u64,
    at: fn(&mut Options) -> Number<'_>,
}

const ANY: u64 = u64::MAX;
const KIB: u64 = 1 << 10;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// The most a writer's piece may be (`SegmentOptions::write_piece`): each
/// writer holds a buffer of it, and there is one a seal and one a merge in
/// flight.
pub(super) const WRITE_PIECE_MOST: usize = 64 << 20;
/// The least a stated memory may be (`Options::memory_budget`). What a
/// store holds of its memory grows with its keys, and once a table is left
/// no more than `SEAL_CAP_FLOOR` (`Options::room_top`), each merge rewrites
/// a partition for the little one such table holds of it and what a load
/// costs grows with the square of what it loads. The least memory puts that
/// off and does not end it: the less is stated, the fewer keys it takes.
const MEMORY_LEAST: u64 = 16 * MIB;
/// The least a partition may be asked to hold (`Options::partition_bytes`).
/// A partition is a file, a mapping and an index, and a seal over all of
/// them a piece for each: at a key a partition a store is a file a key.
pub(super) const PARTITION_LEAST: u64 = KIB;

/// The most a run inline in its record may take (`Options::inline_bytes`):
/// a quarter of what a segment's records may take. A merge cuts its output
/// ahead of a key whose record could take it past that, whatever the record
/// does take (`recs_cut_of`), so what is left under the cut is what a
/// partition may hold: at a run as large as a segment's records together,
/// one key or a few.
const INLINE_MOST: u64 = flatindex::MAX_RECS as u64 / 4;

/// The bounds of every number in `Options` and in its `SegmentOptions`, in
/// the structs' order.
static BOUNDS: &[Bounds] = &[
    // Held to a quarter of what a segment's records may take where the
    // store opens (`hold_seal_under_recs`).
    b("seal_bytes", 0, ANY, |o| Number::Usize(&mut o.seal_bytes)),
    b("seal_max_pct", 0, 100, |o| {
        Number::Usize(&mut o.seal_max_pct)
    }),
    b("segment.block_size", 0, GIB, |o| {
        Number::Usize(&mut o.segment.block_size)
    }),
    b(
        "segment.write_piece",
        4 * KIB,
        WRITE_PIECE_MOST as u64,
        |o| Number::Usize(&mut o.segment.write_piece),
    ),
    b("segment.sync_ahead", 0, ANY, |o| {
        Number::U64(&mut o.segment.sync_ahead)
    }),
    #[cfg(feature = "testing")]
    b("segment.max_recs", 0, ANY, |o| {
        Number::Usize(&mut o.segment.max_recs)
    }),
    b("memory_budget", MEMORY_LEAST, ANY, |o| {
        Number::SomeU64(&mut o.memory_budget)
    }),
    b("l0_trigger", 0, ANY, |o| Number::Usize(&mut o.l0_trigger)),
    // An `int` of the allocator's, held to it (`heap::set_mmap_threshold`).
    b("malloc_mmap_threshold", 0, ANY, |o| {
        Number::Usize(&mut o.malloc_mmap_threshold)
    }),
    b("merge_read_ahead_cipher", 0, GIB, |o| {
        Number::Usize(&mut o.merge_read_ahead_cipher)
    }),
    b("seal_sync_every", 0, ANY, |o| {
        Number::Usize(&mut o.seal_sync_every)
    }),
    #[cfg(feature = "testing")]
    b("zpages_min_bytes", 0, ANY, |o| {
        Number::Usize(&mut o.zpages_min_bytes)
    }),
    // An hour, where the wait between two tries stops doubling
    // (`Seg::z_schedule_retry`).
    #[cfg(feature = "testing")]
    b("zpages_retry_ms", 0, 3_600_000, |o| {
        Number::U64(&mut o.zpages_retry_ms)
    }),
    b("zpages_land_pct", 0, ANY, |o| {
        Number::U32(&mut o.zpages_land_pct)
    }),
    b("zpages_land_cache_pct", 0, ANY, |o| {
        Number::U32(&mut o.zpages_land_cache_pct)
    }),
    b("inline_bytes", 0, INLINE_MOST, |o| {
        Number::Usize(&mut o.inline_bytes)
    }),
    b("partition_bytes", PARTITION_LEAST, ANY, |o| {
        Number::SomeUsize(&mut o.partition_bytes)
    }),
    b("scan_readahead_bytes", 0, ANY, |o| {
        Number::Usize(&mut o.scan_readahead_bytes)
    }),
    b("wal_ahead_bytes", 0, ANY, |o| {
        Number::Usize(&mut o.wal_ahead_bytes)
    }),
    b("scan_cache_bytes", 0, ANY, |o| {
        Number::Usize(&mut o.scan_cache_bytes)
    }),
    #[cfg(feature = "testing")]
    b("scan_cache_auto_bytes", 0, ANY, |o| {
        Number::Usize(&mut o.scan_cache_auto_bytes)
    }),
    #[cfg(feature = "testing")]
    b("scan_cache_ahead_min_blocks", 0, ANY, |o| {
        Number::Usize(&mut o.scan_cache_ahead_min_blocks)
    }),
    #[cfg(feature = "testing")]
    b("ahead_out_of_core_scans", 0, ANY, |o| {
        Number::U64(&mut o.ahead_out_of_core_scans)
    }),
    #[cfg(feature = "testing")]
    b("ahead_in_core_scans_div", 0, ANY, |o| {
        Number::U64(&mut o.ahead_in_core_scans_div)
    }),
    b("forms_from_reader_scans", 0, ANY, |o| {
        Number::Usize(&mut o.forms_from_reader_scans)
    }),
    #[cfg(feature = "testing")]
    b("forms_settle_backlog_pct", 0, 100, |o| {
        Number::Usize(&mut o.forms_settle_backlog_pct)
    }),
    b("upkeep_pace_syncs_bp", 0, ANY, |o| {
        Number::Usize(&mut o.upkeep_pace_syncs_bp)
    }),
    #[cfg(feature = "testing")]
    b("scan_forms_off_stale_writes", 0, ANY, |o| {
        Number::U32(&mut o.scan_forms_off_stale_writes)
    }),
    #[cfg(feature = "testing")]
    b("scan_forms_off_window", 0, ANY, |o| {
        Number::U32(&mut o.scan_forms_off_window)
    }),
    // A table of two to the power of it, a word each.
    #[cfg(feature = "testing")]
    b("scan_forms_off_ghost_bits", 0, 20, |o| {
        Number::U32(&mut o.scan_forms_off_ghost_bits)
    }),
    #[cfg(feature = "testing")]
    b("upkeep_keep_bytes", 0, ANY, |o| {
        Number::Usize(&mut o.upkeep_keep_bytes)
    }),
    b("frozen_bytes", 0, ANY, |o| {
        Number::Usize(&mut o.frozen_bytes)
    }),
    // A shared table's records name their keys by thirty-two-bit offsets
    // (`MemTable::new_shared`).
    b("shared_table_bytes", 0, u32::MAX as u64 - 1, |o| {
        Number::Usize(&mut o.shared_table_bytes)
    }),
    // Twice what zero gives the largest table of the smallest records
    // (`SHARED_ENTRY_BYTES`), eight bytes a slot: 2 GiB.
    b("shared_index_slots", 0, GIB / 4, |o| {
        Number::Usize(&mut o.shared_index_slots)
    }),
    #[cfg(feature = "testing")]
    b("merge_bytes_cap", 0, ANY, |o| {
        Number::U64(&mut o.merge_bytes_cap)
    }),
    // A thread a merge in flight, and one a build ahead.
    #[cfg(feature = "testing")]
    b("merge_parallel", 0, 64, |o| {
        Number::Usize(&mut o.merge_parallel)
    }),
    b("merge_parallel_quiet", 0, 64, |o| {
        Number::Usize(&mut o.merge_parallel_quiet)
    }),
    // The mapping a run of ordered ingest is read through, of the address
    // space alone until the run's file fills it.
    #[cfg(feature = "testing")]
    b("direct_map_bytes", 0, 1024 * GIB, |o| {
        Number::Usize(&mut o.direct_map_bytes)
    }),
    b("forms_convert_from", 0, ANY, |o| {
        Number::Usize(&mut o.forms_convert_from)
    }),
    b("forms_convert_reads", 0, ANY, |o| {
        Number::U32(&mut o.forms_convert_reads)
    }),
    b("forms_trim_bytes", 0, ANY, |o| {
        Number::Usize(&mut o.forms_trim_bytes)
    }),
    b("wal_hold_bytes", 0, ANY, |o| {
        Number::Usize(&mut o.wal_hold_bytes)
    }),
    #[cfg(feature = "testing")]
    b("zpages_ahead_builders", 0, 64, |o| {
        Number::Usize(&mut o.zpages_ahead_builders)
    }),
    b("zpages_hot_growth_pct", 0, 100, |o| {
        Number::U8(&mut o.zpages_hot_growth_pct)
    }),
    // Entries and bytes a loop asks for ahead of itself.
    b("settle_form_ahead", 0, KIB, |o| {
        Number::Usize(&mut o.settle_form_ahead)
    }),
    b("settle_seek_ahead", 0, KIB, |o| {
        Number::Usize(&mut o.settle_seek_ahead)
    }),
    b("settle_value_ahead", 0, 4 * KIB, |o| {
        Number::Usize(&mut o.settle_value_ahead)
    }),
    b("settle_table_ahead", 0, KIB, |o| {
        Number::Usize(&mut o.settle_table_ahead)
    }),
];

const fn b(
    name: &'static str,
    least: u64,
    most: u64,
    at: fn(&mut Options) -> Number<'_>,
) -> Bounds {
    Bounds {
        name,
        least,
        most,
        at,
    }
}

/// The first number of `opts` out of its bounds, refused by its name with
/// what it may be. The options are lent to be read alone.
pub(super) fn check(opts: &mut Options) -> Result<()> {
    for b in BOUNDS {
        let Some(n) = (b.at)(opts).get() else {
            continue;
        };
        if n < b.least || n > b.most {
            let may = match b.most {
                ANY => format!("it may be no less than {}", b.least),
                most => format!("it may be {} to {most}", b.least),
            };
            return Err(unsupported(&format!("{} is {n}: {may}", b.name)));
        }
    }
    Ok(())
}

impl Options {
    /// A test's: every number of the options by name, with the least and
    /// the most it may be.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn numbers() -> impl Iterator<Item = (&'static str, u64, u64)> {
        BOUNDS.iter().map(|b| (b.name, b.least, b.most))
    }

    /// A test's: the number `name` set to `to`, or to the most its type
    /// holds, whatever its bounds.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn set_number(&mut self, name: &str, to: u64) {
        let b = BOUNDS.iter().find(|b| b.name == name);
        let word = usize::try_from(to).unwrap_or(usize::MAX);
        match (b.unwrap_or_else(|| panic!("no number {name}")).at)(self) {
            Number::Usize(n) => *n = word,
            Number::U64(n) => *n = to,
            Number::U32(n) => *n = u32::try_from(to).unwrap_or(u32::MAX),
            Number::U8(n) => *n = u8::try_from(to).unwrap_or(u8::MAX),
            Number::SomeUsize(n) => *n = Some(word),
            Number::SomeU64(n) => *n = Some(to),
        }
    }
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use super::*;

    /// The fields of `name` in `source` whose type is a number, or one
    /// that may be left out, by name.
    fn numbers_of(source: &str, name: &str) -> Vec<String> {
        let head = format!("\npub struct {name} {{\n");
        let body = source.split_once(&head).expect("the struct").1;
        let body = body.split_once("\n}\n").expect("its end").0;
        let field = |l: &str| {
            let (name, of) = l.trim().strip_prefix("pub ")?.split_once(": ")?;
            let of = of.strip_suffix(',')?;
            let of = of.strip_prefix("Option<").map_or(of, |o| &o[..o.len() - 1]);
            let ints = ["usize", "isize", "f32", "f64"];
            let int = ints.contains(&of)
                || of
                    .strip_prefix(['u', 'i'])
                    .is_some_and(|w| w.parse::<u32>().is_ok());
            int.then(|| name.to_string())
        };
        body.lines().filter_map(field).collect()
    }

    /// Every number a store can be opened with has a row here and no row
    /// is of anything else, read from the structs' own source.
    #[test]
    fn every_number_has_its_bounds() {
        let mut fields = numbers_of(include_str!("options.rs"), "Options");
        let seg = numbers_of(include_str!("segment_writer.rs"), "SegmentOptions");
        assert!(fields.len() > 30 && seg.len() > 3, "{fields:?} {seg:?}");
        fields.extend(seg.iter().map(|f| format!("segment.{f}")));
        fields.sort();
        let mut rows: Vec<&str> = BOUNDS.iter().map(|b| b.name).collect();
        rows.sort();
        assert_eq!(rows, fields);
    }

    /// Where no caller's number is asked: a partition that takes the
    /// seal's holds the least one may be asked to, and a segment's writer
    /// made alone, of whose options no store asks anything, holds its piece
    /// to the most a store's may be.
    #[test]
    fn a_number_nobody_checked_is_held_to_its_bounds() {
        let o = Options {
            partition_bytes: None,
            seal_bytes: 0,
            ..Options::default()
        };
        assert_eq!(o.partition_limit() as u64, PARTITION_LEAST);
        let path = crate::scratch::path("bounds-piece");
        let of = SegmentOptions {
            write_piece: usize::MAX,
            ..SegmentOptions::default()
        };
        let w = SegmentWriter::create(&path, &of).unwrap();
        drop(w);
        std::fs::remove_file(&path).unwrap();
    }

    /// A shared table is made at the most its bytes may be, its records
    /// named by offsets that reach every one of them.
    #[test]
    fn a_shared_table_is_made_at_the_most_it_may_hold() {
        let row = BOUNDS.iter().find(|b| b.name == "shared_table_bytes");
        let shape = BlockShape {
            index_populated: false,
            seed: test_seed(),
            pool: None,
            tables: None,
        };
        let most = row.unwrap().most as usize;
        let made =
            |cap| MemTable::new_shared(shape, cap, 1 << 12, false, true, true, false, false, true);
        assert!(made(most).unwrap().shared.is_some());
    }

    /// Each number is refused one past each of its bounds, by its name,
    /// and taken at both; the row reads the field it names; and the
    /// defaults are within them.
    #[test]
    fn a_number_out_of_its_bounds_is_refused_by_its_name() {
        check(&mut Options::default()).unwrap();
        let row = b("a row", 1, 2, |o| Number::Usize(&mut o.seal_bytes));
        assert_eq!((row.name, row.least, row.most), ("a row", 1, 2));
        for b in BOUNDS {
            let at = |to: u64| {
                let mut o = Options::default();
                o.set_number(b.name, to);
                let field = b.name.rsplit('.').next().unwrap();
                let shown = format!("{:?}", (b.at)(&mut o).get().unwrap());
                let said = format!("{o:?}");
                assert!(
                    said.contains(&format!("{field}: {shown}"))
                        || said.contains(&format!("{field}: Some({shown})")),
                    "{}: {to} is not where it was put",
                    b.name
                );
                o
            };
            for n in [b.least, b.most] {
                check(&mut at(n)).unwrap_or_else(|e| panic!("{} at {n}: {e}", b.name));
            }
            let past = [b.least.checked_sub(1), b.most.checked_add(1)];
            for n in past.into_iter().flatten() {
                let e = check_options(&mut at(n)).expect_err(b.name);
                assert_eq!(e.kind(), std::io::ErrorKind::Unsupported, "{e}");
                assert!(
                    e.to_string().contains(&format!("{} is {n}: ", b.name)),
                    "{e}"
                );
            }
        }
        // The largest run inline leaves a segment room for a partition.
        let cut = recs_cut_of(flatindex::MAX_RECS, INLINE_MOST as usize);
        assert!(cut >= flatindex::MAX_RECS / 4 * 3 - 64, "{cut}");
    }
}
