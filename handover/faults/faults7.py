# The faults of the cures of the second review, of the close's answers, of the scans' forms and of the pins' walk (2 January, later).
W = 'src/db/write.rs'; DS = 'src/db/db_seams.rs'; T = 'src/db/memtable.rs'; E = 'src/db/reader_enter.rs'; B = 'src/db/build.rs'; U = 'src/db/upkeep.rs'
SG = 'src/db/segment_work.rs'; D = 'src/db.rs'
F = [
 # A close's failures: what is met once, and the order they are told in.
 (1118, D, "        let met = self.all.iter().position(|m| m.to_string() == words);\n", "        let met = self\n            .all\n            .iter()\n            .position(|m| m.to_string() == words && !ZZ(1118));\n"),
 (1146, D, "        let at = self.all.iter().position(kept).or(self.ended);\n        let at = at.unwrap_or(0);\n",
  "        let at = self.all.iter().position(kept).filter(|_| !ZZ(1146));\n        let at = at.or(self.ended.filter(|_| !crate::zz(1147)));\n        let at = at.unwrap_or(0);\n"),
 (1119, D, "        let others = self.all.iter().map(crate::Error::as_io);\n", "        let others = self\n            .all\n            .iter()\n            .filter(|_| !ZZ(1119))\n            .map(crate::Error::as_io);\n"),
 (1152, DS, "            met.ended = Some(met.add(e));\n", "            let at = met.add(e);\n            met.ended = Some(at).filter(|_| !ZZ(1152));\n"),
 (1149, 'src/db/db_seams.rs', '        shared.begin_close();\n        if let Some(e) = self.pending_err.take() {\n            met.add(e.into());\n        }\n', '        if !crate::zz(1150) {\n            shared.begin_close();\n        }\n        if let Some(e) = self.pending_err.take().filter(|_| !ZZ(1149)) {\n            met.add(e.into());\n        }\n'),
 (1151, 'src/db/db_seams.rs', '        drop(self);\n        for e in shared.left_closing() {\n            met.add_left(e);\n        }\n        met.answer()\n', '        drop(self);\n        for e in shared.left_closing() {\n            if !ZZ(1151) {\n                met.add_left(e);\n            }\n        }\n        met.answer()\n'),
 (1142, 'src/db/db_seams.rs', '        let waited = self.pending_err.is_some();\n', '        let waited = (self.pending_err.is_some() && !ZZ(1142)) || crate::zz(1143);\n'),
 (1145, 'src/db/db_seams.rs', '        let of = |e: &crate::Error| (e.kind(), e.raw_os_error());\n        let again = step(self);\n        let met_again = |e: &crate::Error| !waited && of(e) == of(&first) && of(e).1.is_some();\n        if !again.as_ref().is_err_and(met_again) {\n            met.add(first);\n        }\n        again\n', '        let of = |e: &crate::Error| {\n            let kind = if ZZ(1145) {\n                crate::ErrorKind::Io\n            } else {\n                e.kind()\n            };\n            (kind, e.raw_os_error())\n        };\n        let again = step(self);\n        let met_again = |e: &crate::Error| {\n            !waited\n                && (of(e) == of(&first) || (crate::zz(1148) && of(e).0 == of(&first).0))\n                && (of(e).1.is_some() || crate::zz(1144))\n        };\n        if !again.as_ref().is_err_and(met_again) {\n            met.add(first);\n        }\n        if crate::zz(897) {\n            return Ok(());\n        }\n        again\n'),
 # A conditional write's turn.
 (1125, T, "        if compared > LEAN_COPY && !(done && shared_chunk_len(w) > LEAN_COPY) {\n            self.give_way_asked(c.lock);\n        }\n",
  "        let itself = (done || crate::zz(1153))\n            && (shared_chunk_len(w) > LEAN_COPY || crate::zz(1127))\n            && !crate::zz(1154);\n        if (compared > LEAN_COPY || crate::zz(1126)) && !itself && !ZZ(1125) {\n            self.give_way_asked(c.lock);\n        }\n"),
 # A long scan's end over a store that has closed.
 (1157, E, "            self.leave_by(by, census, true);\n            return self.long_read_gone();\n        };\n", "            self.leave_by(by, census, true);\n            if ZZ(1157) {\n                return;\n            }\n            return self.long_read_gone();\n        };\n"),
 (1158, E, "        // there on.\n        self.long_read_gone();\n    }\n", "        // there on.\n        if !ZZ(1158) {\n            self.long_read_gone();\n        }\n    }\n"),
 (1155, 'src/db/reader_enter.rs', '        if self.slot.is_some() && self.upto.get() == u64::MAX {\n            if self.isolation_now() != Isolation::Dirty {\n', '        if (self.slot.is_some() || ZZ(1155)) && self.upto.get() == u64::MAX {\n            if self.isolation_now() != Isolation::Dirty {\n'),
 (714, E, "            if self.isolation_now() != Isolation::Dirty {\n                let rd = &self.shared.readers;\n                self.upto.set(rd.close_holding(self.own(), IN_PLACE));\n            }\n            self.depth.set(self.depth.get() | ENDED);\n",
  "            let asked = if ZZ(714) {\n                self.isolation.get()\n            } else {\n                self.isolation_now()\n            };\n            if asked != Isolation::Dirty {\n                let rd = &self.shared.readers;\n                self.upto.set(rd.close_holding(self.own(), IN_PLACE));\n            } else if crate::zz(1156) {\n                return;\n            }\n            self.depth.set(self.depth.get() | ENDED);\n"),
 (1159, SG, "    rd.fence_unpin();\n    sweep_waiting(rd, lists);\n}\n", "    if !ZZ(1159) {\n        rd.fence_unpin();\n    }\n    sweep_waiting(rd, lists);\n}\n"),
 (708, E, "        fence_and_sweep(&self.shared.readers, &self.shared.quiet_lists());\n        self.shared.trim_swept();\n", "        fence_and_sweep(&self.shared.readers, &self.shared.quiet_lists());\n        if !ZZ(708) {\n            self.shared.trim_swept();\n        }\n"),
 # The scans' forms and the landings' waits.
 (1165, 'src/db/build.rs', '        if n.is_multiple_of(RECORDS_TOLD) {\n            self.begin();\n        }\n', '        if (n.is_multiple_of(RECORDS_TOLD) && !(crate::zz(1230) && n > 0) || ZZ(1165))\n            && !crate::zz(1173)\n        {\n            self.begin();\n        }\n'),
 (1160, B, "        if after.is_some_and(|after| before < after) {\n            let wall = wall.as_nanos().min(u64::MAX as u128) as u64;\n", "        if (after.is_some_and(|after| before < after) || crate::zz(1161)) && !ZZ(1160) {\n            let wall = wall.as_nanos().min(u64::MAX as u128) as u64;\n            let cpu = if crate::zz(1164) { 0 } else { cpu };\n"),
 (1163, B, "            waits.over();\n            match at {\n", "            if !ZZ(1163) {\n                waits.over();\n            }\n            match at {\n"),
 (1167, U, "    faulted >= building\n        || read\n            && held.saturating_add(faulted) >= building\n            && lately.0 >= lately.1 / UNSCANNED_SHARE\n",
  "    let alone = (faulted >= building && !crate::zz(1172)) && !(ZZ(1167) && faulted == building);\n    let read = (read || crate::zz(1168)) && !crate::zz(1169);\n    alone\n        || read\n            && held.saturating_add(faulted) >= building\n            && (lately.0 >= lately.1 / UNSCANNED_SHARE || crate::zz(1177))\n"),
 (1170, U, "        if !unscanned_costs(held, faulted, blocks, lately, points != u.points) {\n", "        let read = (points != u.points || ZZ(1170)) && !crate::zz(1171);\n        if !unscanned_costs(held, faulted, blocks, lately, read) {\n"),
 # The writer's walk of the pins.
 (1175, T, "            if v < under && end_reaches(s.upto.load(AtomicOrdering::SeqCst), born) {\n                under = v;\n", "            if v < under && (end_reaches(s.upto.load(AtomicOrdering::SeqCst), born) || ZZ(1175)) {\n                under = v;\n"),
 (1176, T, "        let mut low = under + 1;\n", "        let mut low = under + u64::from(!ZZ(1176));\n"),
]
BOTH = 'a_close_tells_of_every_failure_that_waited'
ORDER = 'a_closes_answer_is_of_the_failure_that_matters_most'
FULL = 'power:a_close_on_a_full_disk_tells_of_it_once'
CLOSE = 'power:a_close_that_fails_tells_of_a_write_that_was_not_taken'
CUT = 'power:a_close_past_a_waiting_failure_keeps_every_commit_at_a_power_cut'
JOINS = 'zpages:a_close_answers_the_failed_sync_of_a_build_it_joins'
STOP = 'a_refusal_that_waits_behind_a_stop_is_told_by_the_call_that_takes_it'
TURN = 'a_conditional_write_gives_its_turn_up_past_a_long_compare'
TURN2 = 'a_conditional_write_a_full_table_refuses_gives_its_turn_up_past_a_long_compare'
MOVED = 'a_dropped_store_leaves_nothing_behind_a_long_scan_that_moved_its_handle'
DROPPED = 'a_dropped_store_leaves_nothing_behind_the_read_that_kept_it'
LITMUS = 'a_sweep_behind_an_unpin_and_the_quiet_sweeps_look_never_miss_each_other'
LAND = 'a_landing_that_waits_for_the_records_of_its_bounds_gives_the_forms_up'
WAIT = 'the_wait_is_held_to_the_building_and_to_the_writers_time'
STAND = 'db:forms_nobody_scans_stand_down_until_a_scan'
LONG = 'a_long_scan_alone_on_its_handle_ends_its_pin'
BIRTH = 'a_birth_stands_between_the_ends_of_the_snapshots_beside_it'
FAILS = {
 1118: [ORDER, CLOSE], 1146: [ORDER, JOINS], 1147: [ORDER, CLOSE], 1119: [ORDER, BOTH], 1152: [CLOSE, CUT], 1149: [BOTH, CLOSE, CUT], 1150: [BOTH, CLOSE, CUT],
 1151: [JOINS], 1142: [CLOSE], 1143: [FULL], 1145: [CLOSE, CUT, STOP], 1148: [CLOSE, CUT, BOTH], 1144: [BOTH, CUT, STOP], 897: [CUT, CLOSE, FULL],
 (1125, 1127): [TURN, TURN2], (1153, 1154): [TURN2, TURN], 1157: [DROPPED, MOVED], 1158: [MOVED], 1155: [LONG, MOVED], 714: [LONG], 1156: [MOVED],
 1159: [LITMUS], 708: [DROPPED, MOVED], 1165: [LAND], 1173: [LAND], 1160: [LAND], 1161: [LAND], 1164: [LAND], 1163: [LAND], 1167: [WAIT], 1172: [WAIT, LAND],
 1168: [WAIT, STAND], 1169: [WAIT, STAND], 1177: [WAIT], 1170: [STAND, LAND], 1171: [STAND], 1175: [BIRTH, LONG], 1176: [BIRTH, LONG],
}
# What the survivors' groups found.
FAILS.update({
 1142: ['both_tries_of_a_closes_step_are_told_where_they_differ'],
 1143: ['both_tries_of_a_closes_step_are_told_where_they_differ'],
 1144: ['both_tries_of_a_closes_step_are_told_where_they_differ'],
 1145: ['both_tries_of_a_closes_step_are_told_where_they_differ'],
 1148: ['both_tries_of_a_closes_step_are_told_where_they_differ'],
 897: ['both_tries_of_a_closes_step_are_told_where_they_differ'],
 1149: ['a_closes_end_tells_of_what_waits_and_of_what_the_drop_meets'],
 1150: ['a_closes_end_tells_of_what_waits_and_of_what_the_drop_meets'],
 1155: ['a_random_walk_of_a_handles_operations_leaves_its_word_and_its_view_right'],
 1175: ['a_pin_holds_what_it_stood_between_the_ends_of'],
 1176: ['a_pin_holds_what_it_stood_between_the_ends_of'],
})
FAILS.update({
 1163: ['a_landings_waits_are_told_a_stretch_of_records_at_a_time'],
 1165: ['a_landings_waits_are_told_a_stretch_of_records_at_a_time'],
})
SAME = {
 1157: 'the mark of a moved pin stands only while the moved pin is kept',
}
