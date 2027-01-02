//! The counts a store and its readers keep, and the structs they are read
//! through (`Db::stats`, `Reader::stats`).

use super::*;

/// What the second form has done (`Options::zpages`), read by
/// `Reader::zpage_counts`.
///
/// The first block is the reads' and is summed over every handle's slot; the
/// second is the building thread's, counted where it happens; the third are
/// gauges, taken from the segments live when it is read, named for the end
/// of a pass they are read at.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZCounts {
    /// Cuts a block's build asked of the raw form's heads, and those whose
    /// compare read the record because the heads could not say
    /// (`BuildCtx::cut_at`).
    pub cuts: u64,
    pub cut_records: u64,
    /// Pieces' runs a block's build asked the kernel for ahead of reading
    /// them, out of core (`Reader::pieces_willneed`).
    pub piece_willneeds: u64,
    /// Raw partition spans a scan asked the kernel for ahead of walking
    /// them, out of core (`Reader::blocks_willneed`).
    pub block_willneeds: u64,
    /// Of the spans counted above, those submitted to the kernel: the rest
    /// had their first page resident and were left alone.
    pub willneed_asks: u64,
    /// Runs and strides of heads a settle asked for ahead of the resolves
    /// that seek them, and those submitted (`OrdIndex::willneed_heads`).
    pub head_asks: u64,
    pub head_submitted: u64,
    /// Piece runs whose directory words a block's build asked for ahead of
    /// its record asks, and those submitted (`Blob::willneed_dir`).
    pub dir_willneeds: u64,
    pub dir_asks: u64,
    /// Pieces whose heads a bounds walk asked for whole ahead of the walk,
    /// at a landing or a table's making, and those submitted
    /// (`ask_bounds_heads`).
    pub bounds_head_asks: u64,
    pub bounds_head_submitted: u64,
    /// Block boundaries a bounds walk placed by the boundary's head, no
    /// record read (`Options::bounds_by_heads`), and the boundary records
    /// the walks read: one for every boundary whose head is not the whole
    /// of its key with the option off, and under it only where a key of
    /// the walked source fell inside the head's bracket.
    pub bounds_by_head: u64,
    pub bounds_records: u64,
    /// Bounds walks made at a landing before its publish, a piece against
    /// a partition each, and landings that left theirs, or the rest of them,
    /// to a reader because no table stood to read them
    /// (`Options::land_bounds_read`).
    pub land_bound_walks: u64,
    pub land_bounds_left: u64,
    /// Bounds walks of every kind, a landing's and a reader's own.
    pub bounds_walks: u64,
    /// Point reads and counts of a partition answered from its form file.
    pub reads: u64,
    pub counts: u64,
    /// The stride form's (`Options::zpages_stride`): of `reads`, the point
    /// reads a stride file answered; the value pages the reads checked
    /// against a stride file's row at their first touch in this process,
    /// none for a file the attach trusted as this process's build
    /// (`Options::zpages_stride_trust_built`), and under a cipher every
    /// page a read asked the store's cache for, which is each page of each
    /// read, checked or not (`ZFile::stride_page_asked`); and the values a
    /// form file cursor's stride position handed over, its walks' records
    /// and the values read at it -- the block cache's reads of a stride
    /// partition,
    /// the merge path's walks over it beside the pieces, and the covered
    /// walk of a scan over the partitions alone (`scan_partitions`, its
    /// unsealed keys' emits among them),
    /// which are walks and not point reads, so counted apart from
    /// `stride_reads`.
    pub stride_reads: u64,
    pub stride_page_checks: u64,
    pub stride_cursor_reads: u64,
    /// Keys the walks of a sparse stride form stepped by writing the next
    /// key's field (`Options::zpages_stride_step_direct`).
    pub stride_direct_steps: u64,
    /// Pages decoded to answer them: one for each read or count of a key
    /// that falls in a page's range, the key the page holds and the key it
    /// does not alike, unless the thread's memo holds the group from a
    /// decode before (`memo_hits`). A stored page decodes none, and
    /// neither does a key below the partition's first key, which the fence
    /// answers.
    pub decodes: u64,
    /// Groups a scan read in place, record by record, without a decode.
    pub inplace_groups: u64,
    /// Reads and counts of a partition that went to the raw form because
    /// it had no form file in service: none attached yet, or declined, or
    /// out of service after a check failed.
    pub rawserves: u64,
    /// Reads and counts that went to the raw form because a check failed
    /// on them.
    pub fallbacks: u64,
    /// Reads and counts of a key whose record the fence names no page for:
    /// a record no page holds, which the build left to the raw form on
    /// purpose.
    pub nopage_reads: u64,
    /// Partition walks of a scan served by a form file (`ZFile::scan_at`),
    /// the groups decoded for them, and the runs of records no page holds
    /// that the raw form walked inside them.
    pub scans: u64,
    pub scan_groups: u64,
    pub nopage_scans: u64,
    /// Partition walks of a scan under the form that went to the raw form:
    /// the partition had no form file in its cell, or one out of service, or
    /// a check failed inside the walk and the rest was walked raw (counted
    /// a fallback as well).
    pub raw_scans: u64,
    /// The memo of decoded groups (`Options::zpages_memo`): the opens of a
    /// compressed page it answered, and the ones it did not, each of which
    /// decoded. A stored page is parsed where it lies and consults it for
    /// nothing.
    pub memo_hits: u64,
    pub memo_misses: u64,
    /// Point reads through a form file (`Options::zpages_point_part`,
    /// `Options::zpages_point_keys`): the groups a read decoded only as
    /// far as its key, the bytes those decodes wrote and the bytes the
    /// groups hold, the groups the memo took at their second touch, and
    /// the reads the key table sent straight to their record.
    pub point_parts: u64,
    pub point_part_bytes: u64,
    pub point_part_of: u64,
    pub point_admits: u64,
    pub point_key_hits: u64,
    /// The groups walks decoded into their cursors' own buffers, each a
    /// decode the memo would have taken: counted on the handles' lines, as
    /// the memo's hits are.
    pub walk_owned: u64,
    /// Of those, the groups a walk decoded only as far as it read, the
    /// bytes those decodes wrote and
    /// the bytes the groups hold.
    pub walk_parts: u64,
    pub walk_part_bytes: u64,
    pub walk_part_of: u64,
    /// Walks that asked for the pages after their first at once
    /// (`Options::zpages_scan_prefetch`).
    pub prefetches: u64,
    /// The block path's cursor walks: the page views they built (a cursor
    /// holds one across a page's groups) and the groups whose lines they
    /// asked for ahead, with the bulk walk's asks
    /// (`Options::zpages_bulk_ahead`).
    pub scan_views: u64,
    pub group_aheads: u64,
    /// The fence entries the cursor walks stepped to from the entry before
    /// with no search of the fence (`Options::zpages_cursor_steps`).
    pub cursor_steps: u64,
    /// Form files built, their pages, bytes, the pages that hold their
    /// group verbatim, the decoded bytes of every group, and compress
    /// calls; builds that failed and builds a merge outran.
    pub builds: u64,
    pub build_pages: u64,
    pub build_bytes: u64,
    pub build_stored: u64,
    pub build_group_bytes: u64,
    pub build_calls: u64,
    pub build_failed: u64,
    pub build_orphaned: u64,
    /// Failed builds tried again after their backoff; form files retired for
    /// a page that failed a check and built again; partitions left raw
    /// after the third such rebuild.
    pub build_retries: u64,
    pub rebuilds: u64,
    pub declined_damage: u64,
    /// Builds started on the builder's thread, and the ones its cancel
    /// flag stopped.
    pub build_starts: u64,
    pub build_cancelled: u64,
    /// Builds started on the builder's thread and taken in, whatever came of
    /// them -- attached, left dormant, declined, refused, cancelled, failed,
    /// orphaned, or a spawn that failed -- each counted once: a build is in
    /// flight while `build_starts` is past this, and by no other sum, since
    /// the counts of the outcomes are bumped by builds that are not the
    /// builder's (a finish's `builds`) and not at all for some outcomes (a
    /// decline, an install refused).
    pub build_collected: u64,
    /// Warms started on the builder's thread (`Options::zpages_warm`) and
    /// taken in, each counted once whatever came of it; and the builder's
    /// jobs whose thread has returned, builds and warms alike, a spawn that
    /// failed counted with them. A job is running while `build_starts +
    /// warm_starts` is past `job_ends`, and ended and not yet taken in while
    /// `job_ends` is past `build_collected + warm_collected`. The jobs run
    /// at the idle CPU class, so on a host whose cores are busy a job of
    /// milliseconds takes seconds of the wall; a test that moves the
    /// injected clock holds it while a job runs, or the job's wall on that
    /// clock -- which the dwell is drawn from -- is the test's own pace.
    pub warm_starts: u64,
    pub warm_collected: u64,
    pub job_ends: u64,
    /// Form files built ahead of the controller's decision and left on
    /// disk unattached.
    pub prebuilt: u64,
    /// Builds at a merge's output finish (`Options::zpages_build_at_finish`):
    /// started, built, failed, the merge's waits for a slot, and in flight.
    pub finish_starts: u64,
    pub finish_builds: u64,
    pub finish_failed: u64,
    pub finish_waits: u64,
    pub finish_live: u64,
    /// Builds ahead started beside another build ahead
    /// (`Options::zpages_ahead_builders`).
    pub ahead_paired: u64,
    /// Partitions the builds ahead at landing found with their records out
    /// of the page cache, and left to the controller's build
    /// (`Options::zpages_land_pct`).
    pub ahead_cold: u64,
    /// Form files built ahead in the coding the controller's pick then
    /// refused (`zselect::choose_coding`), given back unattached and
    /// built again in the picked one.
    pub ahead_recoded: u64,
    /// Partitions built ahead under the budget whose records were dropped
    /// and form files asked back as the store passed its whole budget.
    pub ahead_swapped: u64,
    /// Form files whose build dropped them from the page cache as it wrote
    /// them -- a build ahead begun under the selector's line -- asked back
    /// of the kernel whole where the build was taken in past it, and the
    /// bytes asked for (`Options::zpages_ask_dropped`).
    pub dropped_asks: u64,
    pub dropped_ask_bytes: u64,
    /// Conversions whose file was dropped from the page cache as it was
    /// written and asked back where it was taken in
    /// (`Options::zpages_convert_drops_output`).
    pub convert_dropped: u64,
    /// A test's requests for a conversion (`Db::zpages_convert_ask`)
    /// dropped where the segment work took them: with no partition a form
    /// file serves free of a merge, a finish and a build ahead; and at a
    /// partition that may not move, a block file's the stride form has
    /// kept a reason against.
    pub convert_ask_unserved: u64,
    pub convert_ask_unmoved: u64,
    /// Turns of the builder taken at a job's end between two of the
    /// controller's steps (`Options::zpages_drive_at_job_end`).
    pub job_end_drives: u64,
    /// Partitions with no form file whose raw pages the crossing asked for
    /// (`Options::zpages_cross_asks_raw`).
    pub cross_raw_asks: u64,
    /// The bytes the crossing asked the kernel for, those raw pages and the
    /// form files on disk: within the budget, or one partition's.
    pub cross_ask_bytes: u64,
    /// Crossings made at the selector's buy, the land look not having
    /// found the store past its line by then:
    /// one a store at most.
    pub buy_crosses: u64,
    /// The land look's readings of the platform's budget
    /// (`Options::zpages_land_pct`): one at a turn where the partitions
    /// changed since the last reading, and otherwise one a model's period
    /// (`zselect::S1_PERIOD`) at most. None where a test injects the
    /// budget.
    pub land_budget_reads: u64,
    /// Served partitions whose ordered index was dropped a second time
    /// (`Options::zpages_drop_again`), and the bytes of those indexes the
    /// page cache held before the second drop and after it.
    pub raw_redrops: u64,
    pub raw_redrop_before: u64,
    pub raw_redrop_after: u64,
    /// The pages of those indexes left after their drop dirty or under
    /// writeback, by the kernel's count (`cachestat`): pages the advice
    /// skips for their writeback, and every page left where the kernel has
    /// no such count. Where any is, the index's drop is owed again, after
    /// twice the wait (`raw_redrops_owed`), `REDROP_ASKS` asks in all;
    /// `raw_redrops_short` counts the indexes that met that bound with
    /// such pages left.
    pub raw_redrop_busy: u64,
    pub raw_redrops_owed: u64,
    pub raw_redrops_short: u64,
    /// Looks at whether a partition's raw records are resident enough to
    /// stand in for its form file (`Options::zpages_cover_resident`): each
    /// a walk of the partition's records by the kernel's count, or the
    /// test's seam in its place.
    pub cover_looks: u64,
    /// Form files synced before they were named, on their build's thread.
    pub build_synced: u64,
    /// Drops of a build's own output held to the kernel's count and asked
    /// again because the count after found pages left: a cold envelope's
    /// under a cipher, a stride file's before its read-back
    /// (`vault::File::drop_held`).
    pub drops_again: u64,
    /// Held drops that met their bound with pages of the range still in
    /// the page cache: an envelope left warm, or a read-back of the cache.
    pub drops_short: u64,
    /// The I/O class the kernel reported for the last build thread, read
    /// on the thread after it chose: 3 idle, 2
    /// best effort, 0 none, which is best effort at the thread's nice.
    pub build_io_class: u64,
    /// The level within that class the kernel reported for the last build
    /// thread: 7 where it asked the lowest best-effort level
    /// (`Options::zpages_build_low_io`).
    pub build_io_level: u64,
    /// The I/O class and level the kernel reported for the last warm
    /// thread, as for a build thread's (`build_io_class`, `build_io_level`).
    pub warm_io_class: u64,
    pub warm_io_level: u64,
    /// Whether the kernel reported the last build thread in the idle
    /// scheduling class, read on the thread before its build: never, since
    /// no thread of the store takes that class.
    pub build_cpu_idle: u64,
    /// The raw record bytes the builds asked for ahead of their walks
    /// (`ZBUILD_AHEAD`).
    pub build_ahead_bytes: u64,
    /// Records the builds held no page for.
    pub build_nopage: u64,
    /// Warms of form files (`Options::zpages_warm`): how many, the bytes
    /// read, the bytes skipped as resident, and the jobs' microseconds.
    pub warms: u64,
    pub warm_bytes: u64,
    pub warm_skipped: u64,
    /// The warms that read nothing because the form files are more than the
    /// page cache can hold together beside what else of the store stays in
    /// it, their file's bytes counted in `warm_skipped`.
    pub warms_unfit: u64,
    pub warm_us: u64,
    /// Partitions declined, by reason, and the record bytes of the ones
    /// declined for their size.
    pub declined_small: u64,
    pub declined_small_bytes: u64,
    pub declined_block_backed: u64,
    pub declined_oversize: u64,
    pub declined_incompressible: u64,
    pub declined_unplaceable: u64,
    /// Form files attached, and files an attach refused: damaged, or bound
    /// to another segment.
    pub attached: u64,
    pub rejected_damage: u64,
    pub rejected_identity: u64,
    /// Files removed from the directory because no live segment claims
    /// them: form files left by a crash or by a store that ran without the
    /// option, and the temp names of builds that did not finish.
    pub swept: u64,
    /// The controller's (`ZPages::Auto`): the gate word as it stands, the
    /// phase (`zselect::Phase::code`), whether the option is inert under
    /// these options, and the selector's counts.
    pub gate: u8,
    pub phase: u8,
    pub auto_inert: u64,
    pub sel_steps: u64,
    /// The controller's ticks that stepped the selector and have ended:
    /// counted after everything a tick does behind the step, the
    /// builder's turn and the policies' looks. `sel_steps` moves as the
    /// tick begins, so a test that steps the controller waits on this
    /// one, or it reads the store, and changes what the looks read,
    /// between a step and its looks.
    pub tick_ends: u64,
    pub sel_s1: u64,
    pub sel_switches: u64,
    pub sel_trials: u64,
    pub sel_trials_back: u64,
    /// The census (`ZWindow`), summed over the handles' slots: the
    /// windows that counted, the ones with a commit inside, the ones of
    /// both classes that counted for one (`census_mixed`: none of the
    /// other's operations was stamped) and the ones dropped
    /// as moved, and by class the
    /// operations of the windows that counted and their major faults:
    /// the stamped operations' own, scaled to the class's operations
    /// where the draws skipped some; then the costs the
    /// tick last measured, nanoseconds (0: none): a fault, a point read
    /// and a scan that hit under the raw form, and a point read and a
    /// scan through the compact form; and what the selector holds of
    /// them and of the threads that contributed.
    pub census_windows: u64,
    pub census_commit_windows: u64,
    pub census_mixed: u64,
    pub census_moved: u64,
    pub census_reads: u64,
    pub census_read_faults: u64,
    pub census_scans: u64,
    pub census_scan_faults: u64,
    /// The keys the scans of those windows walked, by which the controller
    /// prices a scan through the form.
    pub census_scan_keys: u64,
    /// Over the windows that counted: the operations whose wall and CPU
    /// were stamped, and the busy wall and the CPU of the
    /// windows with no commit inside, nanoseconds, scaled where the draws
    /// skipped operations.
    pub census_stamped: u64,
    pub census_busy_ns: u64,
    pub census_cpu_ns: u64,
    /// What the point reads that faulted waited, their wall less their CPU,
    /// nanoseconds, in windows with a commit inside and without.
    pub census_read_wait_ns: u64,
    pub census_t_f_ns: u64,
    pub census_t_hit_ns: u64,
    pub census_t_hit_scan_ns: u64,
    pub census_t_z_ns: u64,
    pub census_t_z_scan_ns: u64,
    pub sel_t_f_ns: u64,
    pub sel_t_hit_ns: u64,
    pub sel_t_hit_scan_ns: u64,
    pub sel_t_z_ns: u64,
    pub sel_t_z_scan_ns: u64,
    pub sel_threads: u64,
    pub sel_mixed: u64,
    /// The sampler's jobs, the partitions sampled, the ones declined and
    /// the jobs' microseconds; and the selector's samples wanted, builds,
    /// installs, cancelled and suspended builds, exits by kind and
    /// retentions ended.
    pub samples: u64,
    pub sampled: u64,
    pub sample_declined: u64,
    pub sample_us: u64,
    /// The sampler's jobs taken in by the controller's tick, whatever came
    /// of them: `samples` less this is the job in flight.
    pub samples_collected: u64,
    /// The sampler's jobs ended on their thread: `samples` less this is
    /// the job still running, where one ended and not yet taken in is not.
    pub sample_ends: u64,
    /// Readings refreshed from the last sample in place of a sample
    /// (`Options::zpages_build_at_finish`).
    pub sample_refreshed: u64,
    /// Readings made from the form files on disk at the crossing in place
    /// of a fill sample (`Maint::z_reading_from_files`).
    pub sample_from_files: u64,
    /// The price of a fault the last reading carried, nanoseconds; zero
    /// where its timed decodes took no fault.
    pub sample_t_f_ns: u64,
    /// The sampler's estimate of the form's bytes over the partitions it
    /// counted, at its last reading; `file_bytes` is what the build wrote.
    pub sample_w_z_bytes: u64,
    /// Where the selector chooses the coding (`zselect::choose_coding`):
    /// the raw-tail form's bytes at the same reading, the codings chosen,
    /// and the builds started under the raw tails.
    pub sample_w_z_raw_bytes: u64,
    pub coding_picks_block: u64,
    pub coding_picks_raw: u64,
    /// Raw-tail picks taken back for the partitions' growth past the fill
    /// share (`Maint::z_repick`), and the live partitions' form files on
    /// record raw-tailed at each take-back, which the cover leaves out.
    pub coding_repicks: u64,
    pub finish_refused: u64,
    /// Raw-tail picks a reading made before any reader came, taken as the
    /// block coding (`Maint::z_pick_raw_ok`).
    pub coding_unread: u64,
    /// Builds that asked nothing of the stride form for want of room
    /// (`Options::zpages_stride_room`).
    pub stride_no_room: u64,
    /// The conversion between the block and the stride forms
    /// (`Options::zpages_stride_convert`): partitions converted into the
    /// stride form while served, out of it, and the policy's looks.
    pub stride_converts: u64,
    pub stride_converts_back: u64,
    pub stride_convert_looks: u64,
    /// The rents the conversion's last look left its moves at, summed,
    /// microseconds: what each would have saved since it was first offered
    /// (`Options::zpages_stride_convert`). A test's, for holding a period's
    /// rent to the period's reads.
    pub stride_convert_rent_us: u64,
    /// What the conversion's last look held a move in at no rent to: the
    /// forms' bytes as the partitions stood, a conversion in flight counted
    /// where it was going, and the fill of the room less what stands in
    /// the cache beside the forms (`zselect::conversion_room`). A test's,
    /// for setting a budget a known distance from the forms' own bytes.
    pub stride_convert_held: u64,
    pub stride_convert_fill: u64,
    pub builds_raw_tails: u64,
    /// Re-codes of a served partition into the other form
    /// (`Options::zpages_stride_convert`) that installed nothing.
    pub recode_failed: u64,
    /// The hot-raw policy's (`Options::zpages_hot_raw`): partitions released
    /// to the raw form, form files attached again, its looks, and the
    /// partitions it holds raw now.
    pub hot_raw: u64,
    pub hot_back: u64,
    pub hot_looks: u64,
    pub hot_raw_now: u64,
    /// Its asks for a partition's raw pages ahead of a release, and the
    /// asks it dropped.
    pub hot_asks: u64,
    pub hot_dropped: u64,
    /// Its asks for a raw partition's form file pages ahead of the way back
    /// (`Maint::z_hot_back_or_ask`), and the backs taken at the wait's
    /// end with the pages short of the share.
    pub hot_back_asks: u64,
    pub hot_back_waited: u64,
    /// The form files asked for whole where scans came back after a
    /// stretch without one: the looks
    /// that asked, and the files.
    pub rewarms: u64,
    pub rewarm_files: u64,
    /// The rewarms' threads ended: `rewarms` less this is one still asking.
    pub rewarm_ends: u64,
    /// The looks that left a cold form file unasked, the page cache having
    /// no room for it beside what stands there.
    pub rewarms_unfit: u64,
    /// A settle's waits for the form files the store asked the kernel for, their looks at the files'
    /// residency, the asks they made again for files the kernel had left
    /// short, and their milliseconds.
    pub ask_joins: u64,
    pub ask_join_polls: u64,
    pub ask_join_reasks: u64,
    pub ask_join_ms: u64,
    /// The rewarms that trimmed the allocator first
    /// (`Options::zpages_rewarm_trims`), and the resident free bytes the
    /// trims gave back.
    pub rewarm_trims: u64,
    pub rewarm_trim_bytes: u64,
    /// The looks at the page cache's unused room, the fills begun -- point
    /// reads read around while it had room for the store's files -- and
    /// those ended for want of room.
    pub fill_looks: u64,
    pub fills: u64,
    pub fill_ends: u64,
    /// Segment mappings given an advice after their open, one a segment
    /// each time: by a long scan as it enters them, by the point read that
    /// ends a phase of long scans, by a fill, and by a stretch of commits
    /// with nobody reading.
    pub seg_advices: u64,
    /// Segments left the kernel's advice for a stretch of commits with no
    /// read between.
    pub quiets: u64,
    /// The rewarms that asked for the raw form's files, the files asked, the bytes of them
    /// the page cache did not hold, and the files short of the line left
    /// for want of room.
    pub raw_rewarms: u64,
    pub raw_rewarm_files: u64,
    pub raw_rewarm_bytes: u64,
    pub raw_rewarm_short: u64,
    /// Trims of forms given up after which the raw files were looked at to
    /// be asked back (`Maint::z_refill_look`), and the pages of those forms
    /// whose refaults are still to come (`Maint::z_refilling`).
    pub refills: u64,
    pub refill_left: u64,
    /// The settles that asked for the raw form's files and waited for them, and the milliseconds they waited.
    pub raw_settles: u64,
    pub raw_settle_ms: u64,
    /// The segments such a settle mapped into the page tables after its
    /// ask, and the milliseconds the mapping took.
    pub raw_maps: u64,
    pub raw_map_ms: u64,
    /// The partitions whose raw pages were dropped at their form file's
    /// install (`Options::zpages_drop_raw`).
    pub raw_dropped: u64,
    /// Of those, dropped at the gate's turn to the form
    /// (`z_drop_now`).
    pub raw_dropped_at_install: u64,
    /// The builds' wall, their threads' CPU and their major faults, summed
    /// over the builds collected (`zfile::Built::wall_us`).
    pub build_wall_us: u64,
    pub build_cpu_us: u64,
    pub build_majflt: u64,
    pub sel_samples: u64,
    pub sel_builds: u64,
    pub sel_installs: u64,
    pub sel_cancelled: u64,
    pub sel_suspended: u64,
    pub sel_exit_e1: u64,
    pub sel_exit_e2: u64,
    pub sel_exit_e3: u64,
    pub sel_retired: u64,
    /// The rent toward the build's price, and the last reading's price,
    /// nanoseconds; the price stands past the install that forgets the
    /// reading, since a reading from the files on disk is bought in the
    /// step after it lands.
    pub sel_excess_ns: u64,
    pub sel_c_build_ns: u64,
    /// E2's footprint as the tick last computed it: the compact pages the
    /// handles touched, summed, and the raw bound in bytes; and of the
    /// bound, the raw footprints counted whole, the hash and the records of
    /// every partition a stride file serves or the hot-raw policy holds raw.
    pub footprint_pages: u64,
    pub footprint_bytes: u64,
    pub footprint_held: u64,
    /// The model's two populations as the tick last summed them over the
    /// partitions, bytes: the hash regions and the record regions
    /// (`zselect::model_raw`).
    pub model_hash_bytes: u64,
    pub model_record_bytes: u64,
    /// The store's files whole as the tick last summed them, the level-0
    /// pieces' with the partitions'.
    pub model_whole_bytes: u64,
    /// Form files the controller retired.
    pub retired: u64,
    /// Stride files built, and the builds that asked for the stride form
    /// and found the partition does not qualify, by reason, in the order of
    /// `zfile::StrideNo`: a key not of the run's shape, holes, a record not
    /// one value, a width not the run's, a tombstone flag, a run in a block,
    /// a partition under the floor, a file that did not read back, a run
    /// with gaps whose ask of the sparse form the build left for a
    /// conversion (`zpages_stride_sparse`), which is no refusal. A run
    /// in a block and a partition under the floor are counted only where a
    /// conversion asks for the stride form alone; under `ZStride::Forced`
    /// either is the block form's decline as well, and counted once, there
    /// (`declined_block_backed`, `declined_small`).
    pub stride_builds: u64,
    pub stride_declines: [u64; zfile::STRIDE_REASONS],
    /// The stride files among `stride_builds` built in the sparse form,
    /// their keys' numbers held beside the values
    /// (`Options::zpages_stride_sparse`).
    pub stride_sparse_builds: u64,
    /// The live partitions whose served form file is a stride file.
    pub stride_files: u64,
    /// Partitions live, the ones with a form file installed, the ones of
    /// those out of service, and their pages, the pages a first decode has
    /// passed, the pages a check failed, the fences kept in memory, the
    /// files' bytes and the decoded bytes of their groups. The live
    /// partitions with none because they are under the floor are counted
    /// apart (`small_partitions`): a store covered but for a sliver is one
    /// thing, and one whose partitions could not be is another.
    pub partitions: u64,
    pub form_files: u64,
    pub small_partitions: u64,
    pub damaged: u64,
    pub pages: u64,
    pub verified_pages: u64,
    pub bad_pages: u64,
    pub resident_bytes: u64,
    pub file_bytes: u64,
    pub group_bytes: u64,
}

/// What a store has counted of its own work, as `Db::stats` reads it: the
/// writer's and the background's counts over the store's life, and what
/// stands in flight at the read. Every field is a plain number read from
/// the store's counters at the call, none of them synchronised with the
/// others, so a figure is the counter's at its own load and two fields
/// are not one instant. New fields may come in a minor release.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Stats {
    /// The counts the writer's own handle keeps (`Reader::stats`).
    pub reader: ReaderStats,
    /// Microseconds of CPU the segment work's thread has used, as of the
    /// last turn of its loop; zero where the segment work runs inline.
    pub maint_cpu_us: u64,
    /// Microseconds the maintenance pass spent in each of its steps: the
    /// log read and settle; the snapshot's and runs' refresh with the
    /// builds ahead installed; the complete-table fill's walk over the
    /// blocks; and that fill's builds.
    pub pass_us: [u64; 4],
    /// Blocks the complete-table fill walked.
    pub fill_walked: u64,
    /// Passes of the upkeep stamped.
    pub fill_passes: u64,
    /// Fills that stopped at a block for the writer.
    pub fill_cuts: u64,
    /// Fills left for a later pass because the writer had posted a newer
    /// commit.
    pub fill_deferred: u64,
    /// Passes due by a fill a pass before had left and by nothing else.
    pub fill_owed_due: u64,
    /// Partitions the builder ahead left to the scans for the page cache
    /// holding too few of their pages.
    pub ahead_cold: u64,
    /// Copies of heads made under the raw gate, the store's files whole
    /// past the fill share of its budget.
    pub heads_past_fill: u64,
    /// Copies of heads made for a grant of the records' place alone.
    pub heads_beside_copies: u64,
    /// Partition merges started and not yet landed, at the read.
    pub merges_in_flight: usize,
    /// The bytes of those merges' inputs.
    pub merge_in_flight_bytes: u64,
    /// Merges and promotions (a piece made a partition by a link) that
    /// failed for want of room, on the device, in a quota or in memory,
    /// over the store's life. Nothing is lost by one: a `flush` or a
    /// `settle` makes it again, and so, once a while has passed, does the
    /// next plan its range is due in, at a seal's or a merge's landing or a
    /// scan. It is told to a `flush`, `settle`, `checkpoint` or `close` that
    /// waited for it and to no other call; a join of small partitions, which
    /// is optional, is
    /// counted here and told to none. A failed sync is none of these: the
    /// store keeps it. A program that makes none of those calls learns of a
    /// full device from this count, or from the next seal or sync the device
    /// refuses, and not from a commit.
    pub merges_put_off: u64,
    /// The system's code for the last of them (`ENOSPC`, `EDQUOT`,
    /// `ENOMEM`), and `None` once a merge or a promotion has been made
    /// since.
    pub merge_put_off_for: Option<i32>,
    /// The bytes the open walked of the log (the WAL's valid frames, and the
    /// runs of ordered ingest it took, each to its last commit), zero for a
    /// store `Db::create` made.
    pub open_replayed_log_bytes: u64,
    /// The bytes of the live table the open's replay rebuilt, as the seal
    /// threshold counts them.
    pub open_replayed_table_bytes: u64,
    /// Partitions whose forms were carried across a merge that rewrote
    /// them over the same keys.
    pub forms_rebased: u64,
    /// Sparse forms kept across a rewrite with their cuts resolved again.
    pub forms_recut: u64,
    /// The deltas resolved for those forms.
    pub deltas_recut: u64,
    /// Patches the settle wrote in place over a form's own run.
    pub settle_placed: u64,
    /// Sparse forms the settle converted to copies where it grew them
    /// dense.
    pub settle_converted: u64,
    /// The times the fills' room went and nothing was shed.
    pub settle_sheds_declined: u64,
    /// Asks to give the forms up a settle heard between the writes it
    /// applies.
    pub settle_apply_abandons: u64,
    /// The times the forms were given up until a scan, since the writes
    /// outran the upkeep thread or no scan came for what keeping them cost,
    /// and the times the thread gave them up to a writer waiting to drop
    /// them.
    pub upkeep_abandons: u64,
    /// Of those, the ones the thread's own pin decided.
    pub upkeep_abandons_pinned: u64,
    /// The times the writer asked for the forms because what the point reads
    /// and the merges' landings waited for the device on their bytes' account,
    /// and where point reads came the writer for their filing, was more than
    /// building them again takes, less what scans had of them.
    pub upkeep_abandons_unscanned: u64,
    /// Writes lent to the upkeep thread and not yet filed, by its last
    /// report.
    pub upkeep_behind_writes: u64,
    /// Snapshots the seal thread set on the table it was writing.
    pub seal_table_snapshots: u64,
    /// The writer's tables dropped whole, by the site that asked: 1 the log
    /// read when the rebase refused, 2 a settle's error, 4 a direct run's
    /// close, 5 a freeze, 6 a freeze's carry, 7 the upkeep's abandon, 8 the
    /// forms given up, 9 a test's drop (`Db::drop_forms`), 10 a batch
    /// dropped, 11 a run's batch cut out of a table that stands, 12 a handle
    /// that had read the log past where it reads now.
    pub forms_drops: [u64; 16],
    /// The rebase's refusals, by the check that made them.
    pub rebase_refusals: [u64; 16],
    /// Live tables made over the store's life.
    pub table_lives: u64,
    /// The live table the upkeep last looked at, by its number in
    /// `table_lives`, or `u64::MAX` before its first look.
    pub upkeep_look_lives: u64,
    /// Replaced tables the published state keeps for that look.
    pub replaced_kept: usize,
    /// Files the store retired whose unlink failed, over its life.
    pub unlinks_failed: u64,
    /// Of those, the ones still there, to be tried again at waits that
    /// double. A store closed with some leaves them to its next open, which
    /// removes every file no manifest names.
    pub unlinks_owed: u64,
    /// What a store kept in one file has done with its data file, or
    /// `None` for a store of files (`Options::one_file`).
    pub one: Option<OneCounts>,
}

/// What a handle has counted, as `Reader::stats` reads it: its own reads'
/// and writes' counts, and the store's counts every handle shares. Read
/// as `Stats` is, a counter at a time. New fields may come in a minor
/// release.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReaderStats {
    /// Gets, puts and read-modify-writes this handle's lean path over a
    /// shared live table answered.
    pub shared_lean_ops: u64,
    /// Read-modify-writes this handle made of a key the live table lacked,
    /// read below it.
    pub shared_rmw_below: u64,
    /// Reads and read-modify-writes of this handle that a shared live
    /// table's marks sent below it, its index unprobed.
    pub shared_marked_out: u64,
    /// Always zero.
    // The count of an arm that is gone (`Options::shared_fall_always`), read by
    // the suite a build is timed against.
    pub shared_fall_asks: u64,
    /// Inserts this handle probed for again, another writer's insert having
    /// taken the slot first (`Reader::put_if`, `Reader::rmw`).
    pub cond_again: u64,
    /// The times a handle's own cache budget bound
    /// (`Options::scan_cache_auto`).
    pub cache_bindings: u64,
    /// The times a handle's cache budget grew into the room the partitions
    /// leave.
    pub cache_growths: u64,
    /// The looks that cut a budget grown past the store's own, memory having
    /// come short.
    pub cache_cuts: u64,
    /// Those cuts given back whole since.
    pub cache_cuts_returned: u64,
    /// The times a handle's cache budget was granted the raw records'
    /// place.
    pub cache_copies_grants: u64,
    /// The times such a grant was taken back.
    pub cache_copies_revokes: u64,
    /// The trims `Options::forms_trim_bytes` has made.
    pub forms_trims: u64,
    /// The looks at the allocator the trim thread made, trims and not.
    pub forms_trim_looks: u64,
    /// The microseconds those looks took.
    pub forms_trim_us: u64,
    /// Syncs merge writers made behind them (`SegmentOptions::sync_ahead`).
    pub merge_syncs: u64,
    /// Closes scans have begun over a shared live table no handle wrote.
    pub share_closed: u64,
    /// Of those, the ones settled.
    pub share_settled: u64,
}

/// One partition's form file as `Db::zpage_heat` reports it: the partition's
/// lower fence and keys, the file's bytes, the groups decoded from it over
/// its life, counted in sixteens (`zfile::ZFile::decodes16`), the time those
/// decodes took where the form file times them (`Options::z_times_decodes`),
/// and whether it is the record coding's.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ZHeat {
    /// The partition's lower fence.
    pub lo: Vec<u8>,
    /// Its keys.
    pub keys: u64,
    /// The form file's bytes.
    pub file_bytes: u64,
    /// Groups decoded from it over its life, a multiple of sixteen.
    pub decodes: u64,
    /// Nanoseconds those decodes took, where the file times them.
    pub decode_ns: u64,
    /// Whether the file is in the record coding.
    pub coded: bool,
    /// Whether the form file is a stride file, and the reads it counted as
    /// the groups a block file would have opened for them
    /// (`Options::zpages_stride_convert`); a raw-tailed block file's opens
    /// otherwise.
    pub stride: bool,
    /// The groups its reads opened, counted as `stride` says.
    pub opens: u64,
}
