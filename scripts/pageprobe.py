#!/usr/bin/env python3
"""What two megabytes of fresh memory cost this machine, by the way they are
asked for.

    python3 scripts/pageprobe.py [ROUNDS]

A run of ordered ingest keeps its table in blocks of two megabytes, each
mapped fresh, and the first touch of a page of one is the kernel's work: to
find it, to zero it and to map it. Printed are the microseconds of a block's
pages made three ways, over ROUNDS blocks of each (120):

  small, 64 KiB a call   MADV_POPULATE_WRITE over 64 KiB at a time, as a
                         run's writer asks (`ByteArena::pages_to`)
  one such call          each of a block's 32
  one huge page          a block at an address a multiple of its length,
                         advised MADV_HUGEPAGE and touched once

Every block of a kind stays mapped until the last of it is made, so that none
is memory a processor's cache still holds. Where the kernel gave a small page
for a huge one, the line says how many times. Linux only.
"""
import ctypes
import mmap
import sys
import time

BLOCK = 2 << 20
STEP = 64 << 10
POPULATE_WRITE = 23  # MADV_POPULATE_WRITE, Linux 5.14
FLAGS = mmap.MAP_PRIVATE | mmap.MAP_ANONYMOUS


def line(what, us, more=""):
    us.sort()
    at = lambda share: us[int(share * (len(us) - 1))]
    print("%-22s least %7.1f  median %7.1f  ninth tenth %7.1f%s"
          % (what, us[0], at(0.5), at(0.9), more))


def timed(f, *a):
    t = time.perf_counter_ns()
    f(*a)
    return (time.perf_counter_ns() - t) / 1000


def small(rounds):
    kept, whole, each = [], [], []
    for _ in range(rounds):
        m = mmap.mmap(-1, BLOCK, flags=FLAGS)
        calls = [timed(m.madvise, POPULATE_WRITE, at, STEP) for at in range(0, BLOCK, STEP)]
        whole.append(sum(calls))
        each += calls
        kept.append(m)
    return whole, each


def huge(rounds):
    kept, us, not_huge = [], [], 0
    for _ in range(rounds):
        m = mmap.mmap(-1, 2 * BLOCK, flags=FLAGS)
        base = ctypes.addressof(ctypes.c_char.from_buffer(m))
        at = -base % BLOCK
        m.madvise(mmap.MADV_HUGEPAGE, at, BLOCK)
        us.append(timed(m.madvise, POPULATE_WRITE, at, mmap.PAGESIZE))
        # The page's last byte is in memory already where one page came.
        there = (ctypes.c_ubyte * 1)()
        last = ctypes.c_void_p(base + at + BLOCK - mmap.PAGESIZE)
        LIBC.mincore(last, ctypes.c_size_t(mmap.PAGESIZE), there)
        not_huge += not there[0] & 1
        kept.append(m)
    return us, not_huge


LIBC = ctypes.CDLL(None, use_errno=True)

if __name__ == "__main__":
    rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 120
    whole, each = small(rounds)
    line("small, 64 KiB a call", whole)
    line("  one such call", each)
    us, not_huge = huge(rounds)
    line("one huge page", us, "  (%d small)" % not_huge if not_huge else "")
