# The conditions of the two repairs (6eaccb3d8, 208e818c7) and of the tests written since that no list before held.
F = [
 # A seal's answer: the segment work's failure ahead of the write's own refusal.
 (1001, 'src/db/flush.rs', "        if let Some(e) = self.pending_err.take() {\n            return Err(self.refuse_commit(e));\n        }\n        match self.shared.take_maint_err() {\n            Some(e) => Err(self.refuse_for_maint(e)),",
  "        if ZZ(1001) {\n            if let Some(e) = self.shared.take_maint_err() {\n                return Err(self.refuse_for_maint(e));\n            }\n        }\n        if let Some(e) = self.pending_err.take() {\n            return Err(self.refuse_commit(e));\n        }\n        match self.shared.take_maint_err() {\n            Some(e) => Err(self.refuse_for_maint(e)),"),
 # A wait for a landing answers the failure in a store of single writes, which goes past it.
 (1002, 'src/db/flush.rs', "        if self.goes_past() {\n            return None;\n        }\n        let e = self.shared.take_maint_err()?;",
  "        if self.goes_past() && !ZZ(1002) {\n            return None;\n        }\n        let e = self.shared.take_maint_err()?;"),
 # The failure the store keeps met on the way to a fresh table: the write told as refused and not as the kept failure's.
 (1003, 'src/db/write.rs', "                    if self.lost.is_some() {\n                        Db::drop_kept(e);\n                        return false;\n                    }\n                    if self.pending_err.is_none() {",
  "                    if self.lost.is_some() {\n                        if ZZ(1003) {\n                            self.refuse_write(e);\n                        } else {\n                            Db::drop_kept(e);\n                        }\n                        return false;\n                    }\n                    if self.pending_err.is_none() {"),
 # A run that could not be begun: its batch left staged.
 (1004, 'src/db/write.rs', "            let e = self.fail_staged(e);\n            if !crate::zz(825) {",
  "            let e = if ZZ(1004) { e } else { self.fail_staged(e) };\n            if !crate::zz(825) {"),
 # The run's file emptied and removed beside its writer, whose helper may still write into it.
 (1005, 'src/db/write.rs', "                let tmp = d.tmp.clone();\n                drop(d);\n                if !crate::zz(828) {\n                    self.r.mem().stream_unmarked(self.wkey.writing());\n                }\n                let e = self.run_not_begun(&tmp, e);",
  "                let tmp = d.tmp.clone();\n                let beside = if ZZ(1005) {\n                    Some(d)\n                } else {\n                    drop(d);\n                    None\n                };\n                if !crate::zz(828) {\n                    self.r.mem().stream_unmarked(self.wkey.writing());\n                }\n                let e = self.run_not_begun(&tmp, e);\n                drop(beside);"),
 # A write waited out with no turn given.
 (1006, 'src/db/state.rs', "                if spins == 64 {\n                    waits();\n                }\n                give_turn();",
  "                if spins == 64 {\n                    waits();\n                }\n                if !ZZ(1006) {\n                    give_turn();\n                }"),
 # The table's end by its blocks: a stride laid past it.
 (1007, 'src/db/memtable.rs', "            if at >= cap || b >= self.top {\n                return Ok(None);\n            }\n            match self.shared_tail.compare_exchange_weak(",
  "            if at >= cap || (b >= self.top && !ZZ(1007)) {\n                return Ok(None);\n            }\n            match self.shared_tail.compare_exchange_weak("),
 # A writer retired with no sync through the open its bytes were written by.
 (1008, 'src/db/segment_writer.rs', "            .and_then(|()| self.out.file.sync_data())\n            .map_err(|e| self.out.lose(e))\n    }\n\n    /// The keys and values a direct segment's stream holds",
  "            .and_then(|()| match ZZ(1008) {\n                true => Ok(()),\n                false => self.out.file.sync_data(),\n            })\n            .map_err(|e| self.out.lose(e))\n    }\n\n    /// The keys and values a direct segment's stream holds"),
 # A run's file short of its commits taken all the same.
 (1009, 'src/db/segment_writer.rs', "        if run.len() < n {\n            return Err(err(\n                \"segment writer: a run's file holds fewer records than its commits made\",",
  "        if run.len() < n && !ZZ(1009) {\n            return Err(err(\n                \"segment writer: a run's file holds fewer records than its commits made\","),
 # Part of an ordered index let go left under its temp name.
 (1010, 'src/db/segment_open.rs', "                if let Some(o) = Db::ord_name_for(name) {\n                    let _ = vault::remove_file(dir.join(format!(\"{o}.tmp\")));\n                }\n                Ok(false)",
  "                if let Some(o) = Db::ord_name_for(name).filter(|_| !ZZ(1010)) {\n                    let _ = vault::remove_file(dir.join(format!(\"{o}.tmp\")));\n                }\n                Ok(false)"),
 # A checkpoint that asks for an index the store let go.
 (1011, 'src/db.rs', "            return if required { Err(e) } else { Ok(()) };",
  "            return if required || ZZ(1011) { Err(e) } else { Ok(()) };"),
]
ORDER = 'what_waits_is_answered_by_a_seal_and_a_flush_in_a_commits_order'
AGAIN = 'power:a_run_is_synced_by_the_open_that_wrote_it_before_another_goes_on'
PART = 'power:a_refused_step_of_an_owed_index_is_told_by_every_call_after_it'
SHORT = 'a_runs_file_short_of_its_commits_is_refused_and_cut_nowhere'
FAILS = {
 1001: [ORDER], 1002: ['share:a_write_behind_a_waiting_failure_is_made_and_the_failure_told_once', 'share:a_put_over_a_full_table_behind_a_failure_goes_with_its_batch'],
 1003: ['share:a_put_over_a_full_table_behind_a_failure_goes_with_its_batch', 'share:a_conditional_write_behind_a_kept_failure_answers_it'],
 1004: ['durable:a_runs_first_write_that_failed_drops_the_run', 'durable:a_run_refused_with_its_head_written_is_no_run_to_the_open'],
 1005: ['durable:a_run_refused_with_its_head_written_is_no_run_to_the_open', 'durable:a_held_runs_batch_that_fails_behind_its_write_is_written_by_no_drop'],
 1007: ['a_table_at_the_top_of_its_room_is_full_from_the_least_it_is_sealed_with', 'a_full_table_has_about_half_its_bytes_laid_however_many_write_it', 'a_full_shared_table_refuses_a_put_and_writes_nothing_of_it'],
 1008: [AGAIN], 1009: [SHORT], 1010: [PART], 1011: ['power:a_checkpoint_goes_without_an_index_that_was_let_go'],
}
# What the survivors' groups found.
FAILS.update({
 1007: ['a_shared_table_is_full_at_the_end_of_what_it_addresses'],
})
SAME = {
 1003: 'behind a kept failure every reader of what the write left answers alike',
}
SAME.update({
 1005: 'the writer there has no writing helper',
})
SAME.update({
 1006: 'a wait that gives its turn to nobody waits for the same word',
})
