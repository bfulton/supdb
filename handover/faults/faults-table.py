# The faults of a shared table's lock word, of the counts of those who wait for it, of the copy a layered read keeps and of the lean read's second look: all unit tests of src/db/tests/shared_table.rs.
# FAILS names, for each number, the tests that are to fail, the first of them the one the condition is held by. Each ends by an assertion: no fault here leaves a thread waiting.
#  601 the begin takes a reader's hold for a writer's            602 the check does
#  603 a copy no write goes over thrown away past the first look  604 every copy kept there, whatever the lock says
#  605 any hold is none, at the begin and at the check            606 any hold is none, at the check alone
#  607 a reader's hold is none at the hot first look too
#  608 the lean read's last copy under a writer's hold            609 the layered read's
#  610 a put, an append or a delete holds as a reader             611 a conditional write
#  612 a layered read-modify-write                                613 a lean put or read-modify-write
#  614 whoever waited for the lock holds it as a writer           615 a write takes the lock over a reader's hold
#  616 every hold is marked a writer's
#  617 a change moves the word by half a step                     618 the word past the last is not zero
#  619 the last copy given back as past a change                  620 the last copy made with no hold
#  621 one count for every lock                                   622 a turn given up for a waiter of any lock of the table
#  623 a waiter not counted                                       624 a waiter counted for good
#  625 626 627 the turn given up before the lock is given back: in place, laid, lean
#  628 629 630 no turn given up: in place, laid, lean             631 a turn given up past LEAN_COPY bytes written
#  632 a layered copy no write goes over thrown away at the first look   633 every layered copy kept there
#  634 a put's one value taken for one no write goes over         635 a value under an append taken for one a write may go over
#  642 one value appended over nothing taken for one a write may go over
#  At the lean read's second look: 636 an append's value answered as the key's whole; 637 a deleted key answered absent;
#  638 a put's value past the frame copied; 639 an append's; 640 an append's value asked of the lock; 641 a put's not asked
BEGUN = 'a_copy_begun_or_ended_beside_a_hold_is_kept_where_a_read_holds_the_lock'
HELD = 'a_read_of_a_value_whose_lock_is_held_on_to_asks_for_it_after_so_many_looks'
EVERY = 'a_read_whose_every_copy_meets_a_put_ends_under_the_records_lock'
OVER = 'a_write_over_a_value_where_it_lies_holds_its_lock_as_a_writer'
OUT = 'a_write_waits_out_a_reads_hold_of_its_keys_lock'
TURN = 'a_write_of_a_long_value_gives_its_turn_up_while_a_thread_waits_for_its_lock'
SECOND = 'a_lean_reads_second_look_makes_of_each_chain_what_its_first_does'
ROUND = 'a_lock_word_at_its_end_goes_round'
RMW = 'an_rmw_that_overwrites_holds_its_lock_from_its_read_to_its_write'
FAILS = {
 601: [BEGUN, HELD], 602: [BEGUN, HELD], 603: [HELD, SECOND], 604: [EVERY], 605: [HELD, BEGUN], 606: [BEGUN], 607: [HELD],
 608: [EVERY, HELD], 609: [EVERY, HELD], 610: [OVER], 611: [OVER], 612: [OVER, RMW], 613: [OVER, RMW], 614: [HELD], 615: [OUT],
 616: [EVERY, HELD, BEGUN], 617: [OUT, EVERY, ROUND], 618: [ROUND], 619: [EVERY, HELD], 620: [EVERY, HELD],
 621: [TURN], 622: [TURN], 623: [HELD, TURN], 624: [HELD], 625: [TURN], 626: [TURN], 627: [TURN], 628: [TURN], 629: [TURN],
 630: [TURN], 631: [TURN], 632: [EVERY], 633: [EVERY], 634: [EVERY, HELD], 635: [EVERY], 642: [EVERY],
 636: [SECOND], 637: [SECOND], 638: [SECOND], 639: [SECOND], 640: [SECOND], 641: [EVERY],
}
F = [
 (601, 'src/db/memtable.rs', "        let v = seq_begin::<true, _>(lock, LOCK_LOOKS);",
  "        let v = if ZZ(601) {\n            seq_begin::<false, _>(lock, LOCK_LOOKS)\n        } else {\n            seq_begin::<true, _>(lock, LOCK_LOOKS)\n        };"),
 (602, 'src/db/memtable.rs', "        if !over || v.is_some_and(|v| seq_kept::<true, _>(lock, v)) {",
  "        let kept = |v: u32| {\n            if ZZ(602) {\n                seq_kept::<false, _>(lock, v)\n            } else {\n                seq_kept::<true, _>(lock, v)\n            }\n        };\n        if (!over && !crate::zz(603)) || crate::zz(604) || v.is_some_and(kept) {"),
 (605, 'src/db/memtable.rs', "    if AGAIN && word & reader == reader {",
  "    if AGAIN && ZZ(605) {\n        word & !reader\n    } else if (AGAIN || crate::zz(607)) && word & reader == reader {"),
 (606, 'src/db/memtable.rs', "    seq_word::<AGAIN>(lock.load(AtomicOrdering::Relaxed)) == v",
  "    let word = lock.load(AtomicOrdering::Relaxed);\n    if AGAIN && ZZ(606) {\n        return word & !(HeldBy::Reader as u32) == v;\n    }\n    seq_word::<AGAIN>(word) == v"),
 (608, 'src/db/memtable.rs', "        let take = || self.lock_key(lock, HeldBy::Reader);\n        read_again(lock, READ_TRIES - 1, take, || {\n            let (src, len, alone, over) =",
  "        let by = if ZZ(608) { HeldBy::Writer } else { HeldBy::Reader };\n        let take = || self.lock_key(lock, by);\n        read_again(lock, READ_TRIES - 1, take, || {\n            let (src, len, alone, over) ="),
 (609, 'src/db/memtable.rs', "        let take = || self.lock_key(lock, HeldBy::Reader);\n        read_again(lock, READ_TRIES - 1, take, || {\n            let tomb = self.chain_copied(r, out);\n",
  "        let by = if ZZ(609) { HeldBy::Writer } else { HeldBy::Reader };\n        let take = || self.lock_key(lock, by);\n        read_again(lock, READ_TRIES - 1, take, || {\n            let tomb = self.chain_copied(r, out);\n"),
 (610, 'src/db/memtable.rs', "        let v = self.lock_key(c.lock, HeldBy::Writer);\n        self.chain_write_locked(st, l, rd, &c, v, w)\n",
  "        let by = if ZZ(610) { HeldBy::Reader } else { HeldBy::Writer };\n        let v = self.lock_key(c.lock, by);\n        self.chain_write_locked(st, l, rd, &c, v, w)\n"),
 (611, 'src/db/memtable.rs', "        let v = self.lock_key(c.lock, HeldBy::Writer);\n        let head = c.head.load().at();\n",
  "        let by = if ZZ(611) { HeldBy::Reader } else { HeldBy::Writer };\n        let v = self.lock_key(c.lock, by);\n        let head = c.head.load().at();\n"),
 (612, 'src/db/memtable.rs', "        let v = self.lock_key(c.lock, HeldBy::Writer);\n        // Read again under the lock: the probe's view of the chain may be a\n",
  "        let by = if ZZ(612) { HeldBy::Reader } else { HeldBy::Writer };\n        let v = self.lock_key(c.lock, by);\n        // Read again under the lock: the probe's view of the chain may be a\n"),
 (613, 'src/db/memtable.rs', "        let v = self.lock_key(lock, HeldBy::Writer);\n",
  "        let by = if ZZ(613) { HeldBy::Reader } else { HeldBy::Writer };\n        let v = self.lock_key(lock, by);\n"),
 (614, 'src/db/memtable.rs', "        let v = shared_lock(lock, by);\n",
  "        let v = shared_lock(lock, if ZZ(614) { HeldBy::Writer } else { by });\n"),
 (615, 'src/db/memtable.rs', "    if v & LOCK_HELD == 0\n        && lock\n",
  "    let over = ZZ(615) && by == HeldBy::Writer && v & LOCK_READER != 0;\n    if (v & LOCK_HELD == 0 || over)\n        && lock\n"),
 (616, 'src/db/memtable.rs', "                v + by as u32,\n",
  "                v + if ZZ(616) { LOCK_HELD } else { by as u32 },\n"),
 (617, 'src/db/memtable.rs', "    lock.store(v.wrapping_add(LOCK_STEP), AtomicOrdering::Release);",
  "    let next = if crate::zz(618) {\n        v + LOCK_STEP\n    } else {\n        v.wrapping_add(if ZZ(617) { LOCK_STEP / 2 } else { LOCK_STEP })\n    };\n    lock.store(next, AtomicOrdering::Release);"),
 (619, 'src/db/memtable.rs', "    shared_table::held_copied();\n    shared_unlock(lock, v);\n",
  "    shared_table::held_copied();\n    if ZZ(619) {\n        shared_release(lock, v);\n    } else {\n        shared_unlock(lock, v);\n    }\n"),
 (620, 'src/db/memtable.rs', "    let v = take();\n",
  "    let v = if ZZ(620) {\n        lock.load(AtomicOrdering::Relaxed)\n    } else {\n        take()\n    };\n"),
 (621, 'src/db/memtable.rs', "        let at = (std::ptr::from_ref(lock) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);",
  "        let at = if ZZ(621) {\n            0\n        } else {\n            (std::ptr::from_ref(lock) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)\n        };"),
 (622, 'src/db/memtable.rs', "        if st.asked.of(lock).load(AtomicOrdering::Relaxed) != 0 {",
  "        let waits = |n: &AtomicU32| n.load(AtomicOrdering::Relaxed) != 0;\n        if waits(st.asked.of(lock)) || (ZZ(622) && st.asked.0.iter().any(waits)) {"),
 (623, 'src/db/memtable.rs', "        asked.fetch_add(1, AtomicOrdering::Relaxed);",
  "        asked.fetch_add(u32::from(!ZZ(623)), AtomicOrdering::Relaxed);"),
 (624, 'src/db/memtable.rs', "        asked.fetch_sub(1, AtomicOrdering::Relaxed);",
  "        let counted = !crate::zz(623) && !ZZ(624);\n        asked.fetch_sub(u32::from(counted), AtomicOrdering::Relaxed);"),
 (625, 'src/db/memtable.rs', "                shared_release(c.lock, v);\n                l.rewrites += 1;\n                self.give_way(c.lock, value.len());\n",
  "                if ZZ(625) {\n                    self.give_way(c.lock, value.len());\n                }\n                shared_release(c.lock, v);\n                l.rewrites += 1;\n                if !crate::zz(625) && !crate::zz(628) {\n                    self.give_way(c.lock, value.len());\n                }\n"),
 (626, 'src/db/memtable.rs', "        shared_release(c.lock, v);\n        self.give_way(c.lock, shared_chunk_len(w));\n",
  "        if ZZ(626) {\n            self.give_way(c.lock, shared_chunk_len(w));\n        }\n        shared_release(c.lock, v);\n        if !crate::zz(626) && !crate::zz(629) {\n            self.give_way(c.lock, shared_chunk_len(w));\n        }\n"),
 (627, 'src/db/memtable.rs', "        shared_release(lock, v);\n        l.rewrites += 1;\n        self.give_way(lock, len);\n",
  "        if ZZ(627) {\n            self.give_way(lock, len);\n        }\n        shared_release(lock, v);\n        l.rewrites += 1;\n        if !crate::zz(627) && !crate::zz(630) {\n            self.give_way(lock, len);\n        }\n"),
 (631, 'src/db/memtable.rs', "        if len > LEAN_COPY {\n            self.give_way_asked(lock);",
  "        if len > LEAN_COPY || (ZZ(631) && len == LEAN_COPY) {\n            self.give_way_asked(lock);"),
 (632, 'src/db/memtable.rs', "            if seq_kept::<false, _>(lock, v) || !out.one_put(tomb) {",
  "            let whole = crate::zz(633) || (!out.one_put(tomb) && !ZZ(632));\n            if seq_kept::<false, _>(lock, v) || whole {"),
 (634, 'src/db/memtable.rs', "        tomb && self.ends.len() == 1\n",
  "        let one = self.ends.len() == 1 || crate::zz(635);\n        (tomb || crate::zz(642)) && one && !ZZ(634)\n"),
 (636, 'src/db/memtable.rs', "                LeanChain::Alone(src, len) if len <= LEAN_COPY => (src, len, true, false),",
  "                LeanChain::Alone(src, len) if len <= LEAN_COPY || crate::zz(639) => {\n                    (src, len, !ZZ(636), crate::zz(640))\n                }"),
 (637, 'src/db/memtable.rs', "                LeanChain::Deleted => return (Err(LeanRead::Done(0)), false),",
  "                LeanChain::Deleted if ZZ(637) => return (Err(LeanRead::Absent), false),\n                LeanChain::Deleted => return (Err(LeanRead::Done(0)), false),"),
 (638, 'src/db/memtable.rs', "                LeanChain::One(src, len, over) if len <= LEAN_COPY => (src, len, false, over),",
  "                LeanChain::One(src, len, over) if len <= LEAN_COPY || ZZ(638) => {\n                    (src, len, false, over && !crate::zz(641))\n                }"),
]
