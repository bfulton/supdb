# The faults of section 4, item 5: each term of the count of writes into a shared table since a point read.
F = [
 (501, 'src/db/flush.rs', "            .wrote(own_writes.saturating_add(total.wrapping_sub(seen)));",
  "            .wrote(if ZZ(501) {\n                total.wrapping_sub(seen)\n            } else if crate::zz(502) {\n                own_writes\n            } else if crate::zz(503) {\n                0\n            } else if crate::zz(506) {\n                own_writes.saturating_add(total)\n            } else {\n                own_writes.saturating_add(total.wrapping_sub(seen))\n            });"),
 (504, 'src/db/db_log.rs', "        self.left = self.left.saturating_sub(n);",
  "        self.left = if ZZ(504) {\n            self.left.wrapping_sub(n)\n        } else {\n            self.left.saturating_sub(n)\n        };"),
 (505, 'src/db/db_log.rs', "                Some(_) if self.shared.shares => 0,",
  "                Some(_) if self.shared.shares && !ZZ(505) => 0,"),
]
FAILS = {(501, 506): ['share:writes_over_a_shared_tables_keys_count_toward_the_stretch_after_a_point_read']}
