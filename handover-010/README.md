# This release's engine beside the released 0.1.0, one harness, one process

Not for merging. Measured at 7762c564f with `pair010.patch` applied and 0.1.0
vendored beside it:

    git switch --detach 7762c564f
    git fetch origin tag v0.1.0
    mkdir -p bench/vendor/v010-engine
    git archive v0.1.0 Cargo.toml src | tar -x -C bench/vendor/v010-engine
    # in the copy's Cargo.toml: crate-type = ["rlib"]; drop [dev-dependencies],
    # [profile.release], [profile.checked] (vendored-manifest.diff)
    git apply pair010.patch
    sh scripts/deps.sh
    cd bench && cargo build --release --bin bench

`run.sh` holds the pairings' commands (`scripts/pair.sh A B SIZE options`).
`out/` holds the tables of both sittings of each, and of the controls:
`control`, `control18` (supdb against supdb-020) and `aa18` (supdb against
supdb), all at 100000 keys. `tables.txt` is every cell that both sittings put
past 5% the same way (`cells.py`), above 1 a gain for 0.2.0; `five.txt` the
cells asked for by name (`five.py`). Both scripts read the `.out` files from
the directory they run in.

Adapter test: `cargo test --release --features testing --lib pair010 --
--test-threads=1` (get, scan and reopen read back every value, all four arms).

Options: each release's `Options::default()`, but `segment.checksums = false`
(both) and `sync = EveryN(u32::MAX)` (the `-nosync` arms), which is all the
suite's `supdb` and `supdb-nosync` arms move from 0.2.0's defaults. No default
of a field both releases have differs. Fields in one release only are left at
that release's default.
Only 0.1.0: verify_at_open cursor_merge fail_open_pending_sync
zpages_drop_at_install forms_convert_at_walk snapshot_adopt_behind
upkeep_alert_poll_us upkeep_yields manifest_pending ord_durable
zpages_build_idle, SegmentOptions::buffers_mapped.
Only 0.2.0: atomicity direct_puts hash_seed idle_sleep memory_budget key_check
join_partitions merge_past_recs run_opens_below_fence merge_hold_start
create_seam held_runs_whole shared_marks drain_lands_copied ords_behind
seal_room zpages_build_low_io, SegmentOptions::{job_buffers, max_recs, seed}.
