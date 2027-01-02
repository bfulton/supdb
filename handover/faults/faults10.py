# What changed after the last reading: the close's answer, the ends of pins under a range's own cursors, the landings' walks.
ST = 'src/db/state.rs'; RE = 'src/db/reader_enter.rs'; B = 'src/db/build.rs'; M = 'src/db/maint.rs'; U = 'src/db/upkeep.rs'
F = [
 # one failure told once, and never one the store keeps left out
 (1210, 'src/db.rs', '''        if kept || code.is_none() || !self.all.iter().any(said) {
            self.add(e);
        }
''', '''        if (kept && !ZZ(1210))
            || (code.is_none() && !crate::zz(1211))
            || !self.all.iter().any(said)
            || crate::zz(1212)
        {
            self.add(e);
        }
'''),
 # what is left for the close
 (1213, ST, '''        let mut closing = (!self.forked.here()).then(|| self.met_closing());
        match closing.as_deref_mut().and_then(Option::as_mut) {
            Some(met) => met.push(e),
''', '''        let mut closing = (!self.forked.here() || ZZ(1213)).then(|| self.met_closing());
        match closing.as_deref_mut().and_then(Option::as_mut) {
            Some(met) if crate::zz(1214) && !met.is_empty() => {}
            Some(met) => met.push(e),
'''),
 (1215, ST, '''            let waits = self.take_maint_err();
            met.get_or_insert_default().extend(waits);
''', '''            let waits = self.take_maint_err().filter(|_| !ZZ(1215));
            met.get_or_insert_default().extend(waits);
'''),
 (1216, ST, '''        if self.forked.here() {
            return self.take_maint_err().into_iter().collect();
        }
        self.begin_close();
        self.met_closing().take().unwrap_or_default()
''', '''        if self.forked.here() && !ZZ(1216) {
            return self.take_maint_err().into_iter().collect();
        }
        if !crate::zz(1217) {
            self.begin_close();
        }
        self.met_closing().take().unwrap_or_default()
'''),
 # the last cursor of a call in progress
 (1218, RE, '''        if left == 0 && self.depth_plain() > 1 {
            self.cursor_upto.set(false);
            self.depth.set(self.depth.get() | ENDED);
        } else if''', '''        if (left == 0 || crate::zz(1219)) && self.depth_plain() > 1 && !ZZ(1218) {
            self.cursor_upto.set(false);
            if !crate::zz(1220) {
                self.depth.set(self.depth.get() | ENDED);
            }
        } else if'''),
 # a range that is its handle's one call
 (1221, RE, '''        if self.depth.get() & MOVED == 0 && self.outermost() {
            self.long_scan_ends();
        }
''', '''        if (self.depth.get() & MOVED == 0 || ZZ(1221)) && (self.outermost() || crate::zz(1222)) {
            self.long_scan_ends();
        }
'''),
 # a landing's walks, and what they wait
 (1226, B, '''        let Some((before, (c0, t0))) = self.from.take() else {
''', '''        let Some((before, (c0, t0))) = (if ZZ(1226) {
            self.from.get()
        } else {
            self.from.take()
        }) else {
'''),
 (1227, B, '''            if unread() {
                return Ok(false);
            }
''', '''            if unread() && !ZZ(1227) {
                return Ok(crate::zz(1228));
            }
'''),
 (1229, U, '''        let blocks = keys.div_ceil(CACHE_BLOCK).max(1) as u64;
''', '''        let blocks = keys.div_ceil(CACHE_BLOCK).max(usize::from(!ZZ(1229))) as u64;
'''),
 (1231, M, '''        self.opts.land_bounds_read
            && (self.shared.writer_forms_off.load(AtomicOrdering::Acquire)
                || self.shared.own().block_tables.load(AtomicOrdering::Relaxed) == 0)
            && self.shared.table_handles.load(AtomicOrdering::Relaxed) == 0
''', '''        (self.opts.land_bounds_read || ZZ(1231))
            && ((self.shared.writer_forms_off.load(AtomicOrdering::Acquire) && !crate::zz(1232))
                || (self.shared.own().block_tables.load(AtomicOrdering::Relaxed) == 0
                    && !crate::zz(1233)))
            && (self.shared.table_handles.load(AtomicOrdering::Relaxed) == 0 || crate::zz(1234))
'''),
 # a kept failure waits for no seal
 (1235, 'src/db/write.rs', '''        if self.lost.is_some() {
            return Ok(());
        }
        if let Err(e) = self.maint_request(MaintAsk::Seals) {
''', '''        if self.lost.is_some() && !ZZ(1235) {
            return Ok(());
        }
        if let Err(e) = self.maint_request(MaintAsk::Seals) {
'''),
]
CUT = 'durable:a_run_cut_behind_a_failed_sync_is_made_no_segment'
BACK = 'durable:a_runs_batch_that_cannot_be_cut_back_is_kept'
HELD = 'power:a_write_refused_in_every_batch_leaves_the_table_its_seals'
NOT = 'power:a_close_that_fails_tells_of_a_write_that_was_not_taken'
ONCE = 'power:a_close_on_a_full_disk_tells_of_it_once'
KEPT = 'a_close_tells_of_a_failure_that_waited_beside_one_that_is_kept'
TOLD = 'a_want_of_room_left_for_a_close_is_told_once'
LONG = 'a_long_scan_keeps_no_more_than_a_cursor_over_its_walk'
STRETCH = 'a_landings_waits_are_told_a_stretch_of_records_at_a_time'
WALKS = 'a_landing_walks_no_further_for_forms_given_up_beside_it'
FAILS = {
 1200: [HELD], 1201: [HELD], 1202: [HELD], 1203: [HELD], 1204: [CUT, BACK], 1205: [CUT, BACK],
 1206: ['durable:a_run_closed_after_its_kept_sync_failure_answers_the_device_and_reads_on'],
 1207: ['power:a_refused_runs_close_asks_for_the_slot_of_a_store_of_many_ranges'],
 1208: ['power:a_refused_runs_close_asks_for_the_slot_of_a_store_of_many_ranges'],
 1209: [HELD], 1210: [KEPT, TOLD], 1211: [KEPT, TOLD], 1212: [ONCE, TOLD], 1213: [], 1214: [KEPT, TOLD, ONCE],
 1215: [KEPT, TOLD, ONCE], 1216: [], 1217: [KEPT, TOLD], 1218: [LONG], 1219: [LONG], 1220: [LONG],
 1221: [LONG], 1222: [LONG], 1223: [LONG], 1224: [LONG], 1225: [LONG], 1226: [STRETCH], 1227: [WALKS], 1228: [WALKS],
 1229: ['a_store_of_no_key_has_a_block_to_build'], 1230: [STRETCH],
 1231: [WALKS], 1232: [WALKS], 1233: [WALKS], 1234: [WALKS],
}
# What the survivors' groups found.
FAILS.update({
 1227: ['a_landings_walks_end_where_nobody_is_left_to_read_them'],
 1228: ['a_landings_walks_end_where_nobody_is_left_to_read_them'],
 1231: ['db:a_landing_leaves_its_pieces_bounds_where_no_table_stands_to_read_them', 'zpages:the_default_is_the_controller_and_an_off_store_makes_nothing'],
 1232: ['db:a_landing_leaves_its_pieces_bounds_where_no_table_stands_to_read_them', 'zpages:the_default_is_the_controller_and_an_off_store_makes_nothing'],
 1233: ['db:a_landing_leaves_its_pieces_bounds_where_no_table_stands_to_read_them', 'zpages:the_default_is_the_controller_and_an_off_store_makes_nothing'],
 1234: ['db:a_landing_leaves_its_pieces_bounds_where_no_table_stands_to_read_them', 'zpages:the_default_is_the_controller_and_an_off_store_makes_nothing'],
})
FAILS.update({
 1206: ['a_run_held_before_a_kept_failure_is_closed_by_the_next_write'],
 1214: ['a_closing_store_is_left_every_failure'],
 1222: ['a_long_scan_alone_on_its_handle_ends_its_pin'],
 1235: ['power:a_write_that_ends_a_run_under_a_kept_failure_waits_for_no_seal'],
 1191: ['power:a_refused_runs_close_asks_for_the_slot_of_a_store_of_many_ranges'],
 1200: ['power:a_commit_that_answers_a_refusal_tries_no_close'],
 1201: ['power:a_commit_that_answers_a_merge_tries_a_held_runs_close_once'],
 1203: ['power:a_commit_that_answers_a_merge_tries_a_held_runs_close_once'],
 1213: ['a_forked_childs_close_waits_for_no_lock_over_its_failures'],
 1216: ['a_forked_childs_close_waits_for_no_lock_over_its_failures'],
 1217: ['a_closing_store_is_left_every_failure'],
 1220: ['a_cursor_beside_a_snapshot_a_read_or_a_move_leaves_the_ends_they_have', 'a_random_walk_of_a_handles_operations_leaves_its_word_and_its_view_right'],
 1221: ['a_long_scans_end_goes_with_its_handles_last_operation'],
 1224: ['a_range_over_sealed_records_is_long_by_its_bytes'],
})
SAME = {
 1204: 'under a failure the store keeps, which waits for every call, the refusal is put behind it, where no call reads one',
 1202: 'the sync of a store that takes each write by itself is a flush, which hands no table to a seal and marks it',
 1219: 'an end handed on while other cursors stand is taken away with the last of them, as theirs is',
 1232: 'a writer that has given its forms up holds no table, which the count of the tables says too',
 1155: 'the store reads through its own handle inside an operation of its own (WRITER_OP), so no scan of it is at the depth of one call, which is asked first',
}
